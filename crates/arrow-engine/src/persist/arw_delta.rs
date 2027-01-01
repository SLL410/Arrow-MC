//! ARW-only semantic owner: immutable decoded baseline + actual writer WAL.
//! This child does not own mutation state; ordinary validation and planning
//! read the writer's committed overlay, while compaction independently
//! replays ordered ops into an isolated candidate.
use super::*;
use crate::persist::{ArwChunkDeltaRecord, PersistedBlockEntity, arw_be_codec::PAYLOAD_VERSION};
use crate::{
    features::inventory::game_to_wire_stack,
    state::world::{BlockEntityData, ChunkSection},
};
use arrow_game::{item::SlotBox, types::BlockEntityGen};
use arrow_world::arw::{
    v2::{
        ChunkDurabilityMeta, DurableBePayload, encode_archive_with_dictionary_and_durability,
        encode_archive_with_durability,
    },
    wal::{WalBlockEdit, WalBlockEntityChange, WalBlockEntityRecord},
};

#[derive(Debug)]
pub struct ArwRestoredChunk {
    pub pos: ChunkPos,
    pub sections: Box<[Arc<ChunkSection>]>,
    pub biome: u32,
    pub block_entities: BTreeMap<LocalPos, BlockEntityData>,
    pub durability: ChunkDurabilityMeta,
}
#[derive(PartialEq, Eq)]
pub(super) struct DurableArchive {
    pub(super) terrain: ArwV2ArchiveInput,
    pub(super) durability: RegionDurability,
}
pub(super) struct DurableChunkBase {
    meta: ChunkDurabilityMeta,
    bes: BTreeMap<CellPos, WalBlockEntityRecord>,
}
impl DurableChunkBase {
    fn from_data(data: ChunkDurability) -> WalResult<Self> {
        let mut bes = BTreeMap::new();
        for be in data.block_entities {
            if bes
                .insert(
                    (be.x, be.y, be.z),
                    WalBlockEntityRecord {
                        kind: be.kind,
                        generation: be.generation,
                        payload_version: be.payload_version,
                        payload_bytes: be.payload_bytes,
                    },
                )
                .is_some()
            {
                return Err(invalid("duplicate durable BE"));
            }
        }
        Ok(Self {
            meta: data.meta,
            bes,
        })
    }
}
pub(super) fn base_metadata(
    map: RegionDurability,
) -> WalResult<BTreeMap<(i32, i32), DurableChunkBase>> {
    map.into_iter()
        .map(|(coord, data)| Ok((coord, DurableChunkBase::from_data(data)?)))
        .collect()
}
fn local(cell: CellPos) -> WalResult<LocalPos> {
    LocalPos::new(cell.0, cell.1, cell.2).ok_or(invalid("durable cell position"))
}
fn cell_at(section: usize, index: usize) -> CellPos {
    (
        (index & 15) as u8,
        (section as i16) * 16 + ((index >> 8) as i16) - 64,
        ((index >> 4) & 15) as u8,
    )
}
fn canonical_id(store: &ArwV2RegionStore, name: &str) -> WalResult<u32> {
    let id = store
        .official
        .block_state_by_name(name)
        .ok_or(invalid("unknown durable state"))?
        .0;
    if store.state_name(id)? != name {
        return Err(invalid("noncanonical durable state"));
    }
    Ok(id)
}
fn capacity_for(store: &ArwV2RegionStore, state: BlockStateId) -> Option<usize> {
    match store
        .official
        .block_id(state)
        .and_then(|id| store.official.block_name(id))?
    {
        "minecraft:chest" | "minecraft:trapped_chest" | "minecraft:barrel" => Some(27),
        "minecraft:dispenser" | "minecraft:dropper" => Some(9),
        "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => Some(3),
        "minecraft:hopper" => Some(5),
        _ => None,
    }
}
fn wal_be_version(be: &PersistedBlockEntity, version: u16) -> WalResult<WalBlockEntityRecord> {
    Ok(WalBlockEntityRecord {
        kind: be.kind.clone(),
        generation: be.generation.0,
        payload_version: version,
        payload_bytes: be
            .encode_payload_version(version)
            .map_err(|_| invalid("durable BE encoding"))?,
    })
}
fn wal_be(be: &PersistedBlockEntity) -> WalResult<WalBlockEntityRecord> {
    wal_be_version(be, PAYLOAD_VERSION)
}

// R565: compare the exact native content in the version actually owned by
// the durable record. A representation-only change is not a mutation; the
// signed-zero distinction belongs to the unchanged v1 identity bytes.
fn matches_be(
    prior: Option<&WalBlockEntityRecord>,
    input: Option<&PersistedBlockEntity>,
) -> WalResult<bool> {
    match (prior, input) {
        (None, None) => Ok(true),
        (Some(prior), Some(input)) => Ok(*prior == wal_be_version(input, prior.payload_version)?),
        (Some(prior), None) => {
            decode_be(prior)?; // reject unknown/corrupt prior before deletion
            Ok(false)
        }
        (None, Some(_)) => Ok(false),
    }
}
fn decode_be(be: &WalBlockEntityRecord) -> WalResult<PersistedBlockEntity> {
    let value = PersistedBlockEntity::decode_payload(be.payload_version, &be.payload_bytes)
        .map_err(|_| invalid("invalid durable BE payload"))?;
    if value.kind != be.kind || value.generation.0 != be.generation {
        return Err(invalid("durable BE envelope mismatch"));
    }
    Ok(value)
}
fn validated_be(
    store: &ArwV2RegionStore,
    state: u32,
    be: &WalBlockEntityRecord,
) -> WalResult<PersistedBlockEntity> {
    let value = decode_be(be)?;
    let state = BlockStateId(state);
    let kind = store
        .official
        .block_entity_type_for_state(state)
        .and_then(|id| store.official.block_entity_type_name(id));
    let capacity = capacity_for(store, state).ok_or(invalid("unsupported durable BE state"))?;
    let container = value
        .container
        .as_ref()
        .ok_or(invalid("durable container missing slots"))?;
    if kind != Some(value.kind.as_str()) || container.capacity != capacity {
        return Err(invalid("durable BE block kind/capacity mismatch"));
    }
    for item in container.slots.values() {
        game_to_wire_stack(Some(item), &store.official)
            .map_err(|_| invalid("durable item stack invalid"))?;
    }
    Ok(value)
}
fn check_final(
    store: &ArwV2RegionStore,
    state: u32,
    be: Option<&WalBlockEntityRecord>,
) -> WalResult<()> {
    if store
        .official
        .block_requires_block_entity(BlockStateId(state))
    {
        validated_be(
            store,
            state,
            be.ok_or(invalid("required durable BE absent"))?,
        )?;
    } else if be.is_some() {
        return Err(invalid("orphan durable BE"));
    }
    Ok(())
}
fn check_revision(
    store: &ArwV2RegionStore,
    prior_state: u32,
    state: u32,
    prior: &WalBlockEntityRecord,
    post: &WalBlockEntityRecord,
) -> WalResult<()> {
    // Same incarnation retains its actual identity and never rewinds either
    // revision. Content changes require both fences to advance.
    let old = decode_be(prior)?;
    let new = decode_be(post)?;
    if old.kind != new.kind
        || store.official.block_id(BlockStateId(prior_state))
            != store.official.block_id(BlockStateId(state))
        || new.container_rev < old.container_rev
    {
        return Err(invalid("durable BE incarnation/revision rewind"));
    }
    let (Some(a), Some(b)) = (&old.container, &new.container) else {
        return Err(invalid("durable container missing"));
    };
    if a.capacity != b.capacity
        || b.revision < a.revision
        || (a.slots != b.slots
            && (b.revision <= a.revision || new.container_rev <= old.container_rev))
    {
        return Err(invalid("durable container content revision rewind"));
    }
    Ok(())
}
struct CurrentChunk<'a> {
    coord: (i32, i32),
    sections: &'a [Arc<CompactSection>],
    palette: &'a PaletteIds,
    base: &'a DurableChunkBase,
    overlay: Option<&'a RegionWalOverlay>,
}
impl CurrentChunk<'_> {
    fn state(&self, store: &ArwV2RegionStore, cell: CellPos) -> WalResult<u32> {
        if let Some(name) = self
            .overlay
            .and_then(|o| o.block_edits.get(&self.coord))
            .and_then(|e| e.get(&cell))
        {
            return canonical_id(store, name);
        }
        let (section, index) = block_indices(cell.0, cell.1, cell.2);
        let local = section_value(
            self.sections
                .get(section)
                .ok_or(invalid("durable section absent"))?,
            index,
        );
        self.palette
            .states
            .get(local as usize)
            .copied()
            .ok_or(invalid("durable palette index"))
    }
    fn be(&self, cell: CellPos) -> Option<&WalBlockEntityRecord> {
        if let Some(post) = self
            .overlay
            .and_then(|o| o.durable_block_entity_edits.get(&self.coord))
            .and_then(|e| e.get(&cell))
        {
            return post.as_ref();
        }
        self.base.bes.get(&cell)
    }
    fn meta(&self) -> ChunkDurabilityMeta {
        let base = self.base.meta;
        if let Some(wal) = self
            .overlay
            .and_then(|o| o.chunk_durability.get(&self.coord))
        {
            ChunkDurabilityMeta {
                be_gen_high_water: base.be_gen_high_water.max(wal.be_gen_high_water),
                ..*wal
            }
        } else {
            base
        }
    }
}
struct DeltaFacts {
    blocks: BTreeMap<CellPos, u32>,
    meta: ChunkDurabilityMeta,
    changed: bool,
}
fn validate_delta(
    store: &ArwV2RegionStore,
    prior: &CurrentChunk<'_>,
    op: &WalOp,
) -> WalResult<DeltaFacts> {
    op.validate(RegionCoord::from_chunk(prior.coord.0, prior.coord.1))?;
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
        return Err(invalid("ARW-only mode accepts tag12 mutations"));
    };
    let old = prior.meta();
    if (*cx, *cz) != prior.coord || *save_gen <= old.save_gen {
        return Err(invalid("stale durable chunk generation"));
    }
    let ids = block_palette
        .iter()
        .map(|name| canonical_id(store, name))
        .collect::<WalResult<Vec<_>>>()?;
    let blocks: BTreeMap<_, _> = block_edits
        .iter()
        .map(|e| ((e.x, e.y, e.z), ids[e.palette_index as usize]))
        .collect();
    let changes: BTreeMap<_, _> = be_changes.iter().map(|e| ((e.x, e.y, e.z), e)).collect();
    let touched: BTreeSet<_> = blocks.keys().chain(changes.keys()).copied().collect();
    let mut high = old.be_gen_high_water;
    let mut changed = false;
    for cell in touched {
        let prior_state = prior.state(store, cell)?;
        let state = blocks.get(&cell).copied().unwrap_or(prior_state);
        let previous = prior.be(cell);
        let post = if let Some(change) = changes.get(&cell) {
            if change.expected_gen != previous.map(|be| be.generation) {
                return Err(invalid("durable BE generation CAS"));
            }
            if let Some(next) = &change.postimage {
                if previous.is_some_and(|p| p.generation == next.generation) {
                    let p = previous.ok_or(invalid("durable BE CAS prior absent"))?;
                    check_revision(store, prior_state, state, p, next)?;
                } else if next.generation <= old.be_gen_high_water {
                    return Err(invalid("durable BE generation reuse"));
                }
                high = high.max(next.generation);
            }
            if let Some(p) = previous {
                high = high.max(p.generation);
            }
            changed |= previous != change.postimage.as_ref();
            change.postimage.as_ref()
        } else {
            if previous.is_some()
                && store.official.block_id(BlockStateId(prior_state))
                    != store.official.block_id(BlockStateId(state))
            {
                return Err(invalid("durable BE state change needs lifecycle CAS"));
            }
            previous
        };
        check_final(store, state, post)?;
        changed |= prior_state != state;
    }
    Ok(DeltaFacts {
        blocks,
        meta: ChunkDurabilityMeta {
            save_gen: *save_gen,
            last_input_sha256: *content_hash,
            be_gen_high_water: high,
        },
        changed,
    })
}
impl ValidatedBase {
    fn current_durable<'a>(
        &'a self,
        coord: (i32, i32),
        overlay: &'a RegionWalOverlay,
    ) -> WalResult<CurrentChunk<'a>> {
        let chunk = self
            .chunks
            .get(&coord)
            .ok_or(invalid("durable chunk absent"))?;
        let base = self
            .durable
            .get(&coord)
            .ok_or(invalid("durable chunk metadata absent"))?;
        Ok(CurrentChunk {
            coord,
            sections: &chunk.sections,
            palette: &self.palette,
            base,
            overlay: Some(overlay),
        })
    }
    pub(super) fn validate_durable(
        &self,
        store: &ArwV2RegionStore,
        overlay: &RegionWalOverlay,
        op: &WalOp,
    ) -> WalResult<()> {
        let WalOp::CommitChunkDelta { cx, cz, .. } = op else {
            return Err(invalid("ARW-only mode requires tag12"));
        };
        validate_delta(store, &self.current_durable((*cx, *cz), overlay)?, op).map(|_| ())
    }
}
impl WriterValidator {
    fn inspect<T>(
        &self,
        writer: &RegionWalWriter,
        f: impl FnOnce(&ValidatedBase, &RegionWalOverlay) -> WalResult<T>,
    ) -> WalResult<T> {
        if !self.durable
            || writer.is_poisoned()
            || writer.schema_binding() != Some(self.store.schema)
        {
            return Err(invalid("unhealthy or non-durable writer"));
        }
        let slot = self.base.lock().map_err(|_| WalError::Poisoned)?;
        let image = slot
            .as_ref()
            .filter(|image| image.path.as_path() == writer.active_base_path())
            .ok_or(WalError::Corrupt("durable generation mismatch"))?;
        f(image, writer.overlay())
    }
    pub(in crate::persist) fn chunk_meta(
        &self,
        writer: &RegionWalWriter,
        chunk: ChunkPos,
    ) -> WalResult<ChunkDurabilityMeta> {
        self.inspect(writer, |image, overlay| {
            Ok(image.current_durable((chunk.x, chunk.z), overlay)?.meta())
        })
    }
    /// Recovery validates a saved, not-yet-appended op against the input and
    /// current durable preimage. It never rebuilds or substitutes the op.
    pub(in crate::persist) fn verify_pending_delta(
        &self,
        writer: &RegionWalWriter,
        record: &ArwChunkDeltaRecord,
        hash: [u8; 32],
        op: &WalOp,
    ) -> WalResult<()> {
        self.inspect(writer, |image, overlay| {
            let coord = (record.chunk.x, record.chunk.z);
            let prior = image.current_durable(coord, overlay)?;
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
                return Err(invalid("expected durable tag12 intent"));
            };
            if (*cx, *cz) != coord || *save_gen != record.save_gen.0 || *content_hash != hash {
                return Err(invalid("durable intent input identity"));
            }
            op.validate(image.region)?;
            let ids = block_palette
                .iter()
                .map(|name| canonical_id(&self.store, name))
                .collect::<WalResult<Vec<_>>>()?;
            let mut blocks: BTreeMap<_, _> = block_edits
                .iter()
                .map(|e| ((e.x, e.y, e.z), ids[e.palette_index as usize]))
                .collect();
            let mut changes: BTreeMap<_, _> =
                be_changes.iter().map(|e| ((e.x, e.y, e.z), e)).collect();
            for (pos, state) in &record.blocks {
                let cell = (pos.x, pos.y, pos.z);
                self.store
                    .validate_block_state_id(self.store.schema, state.0)?;
                let expected = if prior.state(&self.store, cell)? == state.0 {
                    None
                } else {
                    Some(state.0)
                };
                if blocks.remove(&cell) != expected {
                    return Err(invalid("durable intent block delta mismatch"));
                }
            }
            for (pos, post) in &record.block_entities {
                let cell = (pos.x, pos.y, pos.z);
                let old = prior.be(cell);
                let actual = changes.remove(&cell);
                if !matches_be(old, post.as_ref())? {
                    let change = actual.ok_or(invalid("durable intent missing BE delta"))?;
                    // Verify the immutable saved operation against the input
                    // in its OWN version. Do not replace its postimage or op.
                    if change.expected_gen != old.map(|be| be.generation)
                        || !matches_be(change.postimage.as_ref(), post.as_ref())?
                    {
                        return Err(invalid("durable intent BE delta mismatch"));
                    }
                } else if actual.is_some() {
                    return Err(invalid("durable intent redundant BE delta"));
                }
            }
            if !blocks.is_empty() || !changes.is_empty() {
                return Err(invalid("durable intent contains unrequested cells"));
            }
            validate_delta(&self.store, &prior, op).map(|_| ())
        })
    }
    pub(in crate::persist) fn plan_delta(
        &self,
        writer: &RegionWalWriter,
        record: &ArwChunkDeltaRecord,
        hash: [u8; 32],
    ) -> WalResult<Option<WalOp>> {
        self.inspect(writer, |image, overlay| {
            let coord = (record.chunk.x, record.chunk.z);
            let prior = image.current_durable(coord, overlay)?;
            let meta = prior.meta();
            if record.save_gen.0 < meta.save_gen {
                return Err(invalid("stale durable chunk generation"));
            }
            if record.save_gen.0 == meta.save_gen {
                return if hash == meta.last_input_sha256 {
                    Ok(None)
                } else {
                    Err(invalid("conflicting equal chunk generation"))
                };
            }
            let mut block_palette = Vec::new();
            let mut indices = BTreeMap::new();
            let mut block_edits = Vec::new();
            for (pos, state) in &record.blocks {
                let cell = (pos.x, pos.y, pos.z);
                local(cell)?;
                self.store
                    .validate_block_state_id(self.store.schema, state.0)?;
                if prior.state(&self.store, cell)? == state.0 {
                    continue;
                }
                let index = match indices.entry(state.0) {
                    std::collections::btree_map::Entry::Occupied(e) => *e.get(),
                    std::collections::btree_map::Entry::Vacant(e) => {
                        let index = u32::try_from(block_palette.len())
                            .map_err(|_| WalError::Limit("durable palette"))?;
                        block_palette.push(self.store.state_name(state.0)?);
                        e.insert(index);
                        index
                    }
                };
                block_edits.push(WalBlockEdit {
                    x: pos.x,
                    y: pos.y,
                    z: pos.z,
                    palette_index: index,
                });
            }
            let mut be_changes = Vec::new();
            for (pos, post) in &record.block_entities {
                let cell = (pos.x, pos.y, pos.z);
                local(cell)?;
                let previous = prior.be(cell);
                if matches_be(previous, post.as_ref())? {
                    continue;
                }
                let postimage = post.as_ref().map(wal_be).transpose()?;
                be_changes.push(WalBlockEntityChange {
                    x: pos.x,
                    y: pos.y,
                    z: pos.z,
                    expected_gen: previous.map(|p| p.generation),
                    postimage,
                });
            }
            let op = WalOp::CommitChunkDelta {
                cx: coord.0,
                cz: coord.1,
                save_gen: record.save_gen.0,
                content_hash: hash,
                block_palette,
                block_edits,
                be_changes,
            };
            validate_delta(&self.store, &prior, &op)?;
            Ok(Some(op))
        })
    }
}

impl ArwV2RegionStore {
    pub(in crate::persist) fn durable_writer_validator(&self) -> Arc<WriterValidator> {
        Arc::new(WriterValidator {
            store: Self {
                official: Arc::clone(&self.official),
                schema: self.schema,
                codec: self.codec.clone(),
            },
            durable: true,
            base: Default::default(),
        })
    }
    pub(super) fn decode_durable<R: Read + Seek>(
        &self,
        region: RegionCoord,
        source: R,
    ) -> WalResult<DurableArchive> {
        let (terrain, durability) = self.decode_image(region, source)?;
        if durability.len() != terrain.chunks.len() {
            return Err(invalid("missing ARW-only chunk durability metadata"));
        }
        let palette = self.palette(&terrain)?;
        for chunk in &terrain.chunks {
            if !chunk.block_entities.is_empty() {
                return Err(invalid("legacy BE requires explicit migration"));
            }
            let coord = (chunk.cx, chunk.cz);
            let data = durability
                .get(&coord)
                .ok_or(invalid("missing ARW-only chunk metadata"))?;
            let base = DurableChunkBase::from_data(data.clone())?;
            let current = CurrentChunk {
                coord,
                sections: &chunk.block_sections,
                palette: &palette,
                base: &base,
                overlay: None,
            };
            for (&cell, be) in &base.bes {
                local(cell)?;
                if be.generation > base.meta.be_gen_high_water {
                    return Err(invalid("durable BE high water"));
                }
                check_final(self, current.state(self, cell)?, Some(be))?;
            }
            // A required BE with no durable record must not be reconstructed
            // as air or a default empty container. Uniform non-BE is O(1).
            for (section, storage) in chunk.block_sections.iter().enumerate() {
                match storage.as_ref() {
                    CompactSection::Uniform(id) => {
                        let state = BlockStateId(palette.states[*id as usize]);
                        if self.official.block_requires_block_entity(state) {
                            for index in 0..SECTION_VOLUME {
                                if !base.bes.contains_key(&cell_at(section, index)) {
                                    return Err(invalid("required durable BE absent"));
                                }
                            }
                        }
                    }
                    CompactSection::Dense(cells) => {
                        for (index, &id) in cells.iter().enumerate() {
                            let state = BlockStateId(palette.states[id as usize]);
                            if self.official.block_requires_block_entity(state)
                                && !base.bes.contains_key(&cell_at(section, index))
                            {
                                return Err(invalid("required durable BE absent"));
                            }
                        }
                    }
                }
            }
        }
        Ok(DurableArchive {
            terrain,
            durability,
        })
    }

    fn replay_durable(
        &self,
        region: RegionCoord,
        bytes: &[u8],
        overlay: &RegionWalOverlay,
    ) -> WalResult<DurableArchive> {
        let mut archive = self.decode_durable(region, Cursor::new(bytes))?;
        let mut palette = self.palette(&archive.terrain)?;
        let mut seq = overlay.compacted_through_seq;
        let mut invalid_wire = BTreeSet::new();
        for record in &overlay.ordered_records {
            if seq.checked_add(1) != Some(record.seq) {
                return Err(WalError::Corrupt("durable replay sequence"));
            }
            let WalOp::CommitChunkDelta {
                cx, cz, be_changes, ..
            } = &record.op
            else {
                return Err(invalid("legacy WAL op in durable mode"));
            };
            let coord = (*cx, *cz);
            let index = archive
                .terrain
                .chunks
                .binary_search_by_key(&coord, |c| (c.cx, c.cz))
                .map_err(|_| invalid("durable replay absent chunk"))?;
            let data = archive
                .durability
                .get(&coord)
                .ok_or(invalid("durable replay absent metadata"))?;
            let base = DurableChunkBase::from_data(data.clone())?;
            let current = CurrentChunk {
                coord,
                sections: &archive.terrain.chunks[index].block_sections,
                palette: &palette,
                base: &base,
                overlay: None,
            };
            let facts = validate_delta(self, &current, &record.op)?;
            let chunk = &mut archive.terrain.chunks[index];
            for (cell, state) in facts.blocks {
                let (section, index) = block_indices(cell.0, cell.1, cell.2);
                let target = chunk
                    .block_sections
                    .get_mut(section)
                    .ok_or(invalid("durable replay section"))?;
                let local = match palette.indices.entry(state) {
                    std::collections::btree_map::Entry::Occupied(e) => *e.get(),
                    std::collections::btree_map::Entry::Vacant(e) => {
                        let id = u32::try_from(palette.states.len())
                            .map_err(|_| WalError::Limit("durable archive palette"))?;
                        archive
                            .terrain
                            .palettes
                            .blocks
                            .push(self.state_name(state)?);
                        palette.states.push(state);
                        e.insert(id);
                        id
                    }
                };
                if section_value(target, index) == local {
                    continue;
                }
                if let CompactSection::Uniform(id) = target.as_ref() {
                    let mut cells = Box::new([*id; SECTION_VOLUME]);
                    cells[index] = local;
                    *target = Arc::new(CompactSection::Dense(cells));
                } else if let CompactSection::Dense(cells) = Arc::make_mut(target) {
                    cells[index] = local;
                }
            }
            let mut bes = base.bes;
            for change in be_changes {
                let cell = (change.x, change.y, change.z);
                if let Some(post) = &change.postimage {
                    bes.insert(cell, post.clone());
                } else {
                    bes.remove(&cell);
                }
            }
            let mut block_entities: Vec<_> = bes
                .into_iter()
                .map(|((x, y, z), be)| DurableBePayload {
                    x,
                    y,
                    z,
                    kind: be.kind,
                    generation: be.generation,
                    payload_version: be.payload_version,
                    payload_bytes: be.payload_bytes,
                })
                .collect();
            block_entities.sort_unstable_by_key(|be| (be.x, be.z, be.y));
            archive.durability.insert(
                coord,
                ChunkDurability {
                    meta: facts.meta,
                    block_entities,
                },
            );
            if facts.changed {
                mark_wire_neighbors(&mut invalid_wire, coord);
            }
            seq = record.seq;
        }
        if seq != overlay.last_seq {
            return Err(WalError::Corrupt("durable replay head"));
        }
        for chunk in &mut archive.terrain.chunks {
            if invalid_wire.contains(&(chunk.cx, chunk.cz)) {
                chunk.wire_cache = None;
            }
        }
        normalize(&mut archive.terrain);
        Ok(archive)
    }
    fn expected_durable(
        &self,
        region: RegionCoord,
        base: &Path,
        plan: &CompactionPlan,
    ) -> WalResult<DurableArchive> {
        if plan.snapshot_through_seq != plan.overlay.last_seq {
            return Err(invalid("durable compaction cut"));
        }
        let bytes = read_bytes(base)?;
        if <[u8; 32]>::from(Sha256::digest(&bytes)) != plan.base_sha256 {
            return Err(WalError::Corrupt("durable compaction base SHA"));
        }
        self.replay_durable(region, &bytes, &plan.overlay)
    }
    fn encode_durable_verified(&self, archive: &DurableArchive) -> WalResult<Vec<u8>> {
        let bytes = match &self.codec {
            Codec::Ordinary(codec) => encode_archive_with_durability(
                &archive.terrain,
                codec.as_ref(),
                &archive.durability,
            ),
            Codec::Dictionary(codec) => encode_archive_with_dictionary_and_durability(
                &archive.terrain,
                codec.as_ref(),
                &archive.durability,
            ),
        }
        .map_err(corrupt)?;
        if self.decode_durable(archive.terrain.region, Cursor::new(&bytes))? != *archive {
            return Err(WalError::Corrupt("durable archive postimage mismatch"));
        }
        Ok(bytes)
    }
    pub(in crate::persist) fn build_durable_compaction(
        &self,
        region: RegionCoord,
        base: &Path,
        plan: &CompactionPlan,
    ) -> WalResult<Vec<u8>> {
        self.encode_durable_verified(&self.expected_durable(region, base, plan)?)
    }
    pub(super) fn validate_durable_compaction(
        &self,
        region: RegionCoord,
        base: &Path,
        plan: &CompactionPlan,
        new_bytes: &[u8],
    ) -> WalResult<()> {
        let expected = self.expected_durable(region, base, plan)?;
        if self.decode_durable(region, Cursor::new(new_bytes))? != expected {
            return Err(WalError::Corrupt("durable compaction semantic mismatch"));
        }
        Ok(())
    }
    pub(in crate::persist) fn write_durable_region_snapshot(
        &self,
        path: &Path,
        mut input: ArwV2ArchiveInput,
        sync: &dyn DirectorySync,
    ) -> WalResult<()> {
        normalize(&mut input);
        let durability = input
            .chunks
            .iter()
            .map(|c| {
                (
                    (c.cx, c.cz),
                    ChunkDurability {
                        meta: ChunkDurabilityMeta::default(),
                        block_entities: Vec::new(),
                    },
                )
            })
            .collect();
        let archive = DurableArchive {
            terrain: input,
            durability,
        };
        let bytes = self.encode_durable_verified(&archive)?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        sync.sync_dir(parent)?;
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        if self.decode_durable(archive.terrain.region, open_regular(path)?)? != archive {
            return Err(WalError::Corrupt("durable staged archive postimage"));
        }
        sync.sync_dir(parent)
    }
    /// Only startup/explicit restore reads full region. No archive wire frames
    /// are exposed, including cross-region dependency frames; the live baker
    /// obtains fresh state and recomputes current neighbors.
    pub fn read_arw_region(
        &self,
        region: RegionCoord,
        writer: &RegionWalWriter,
    ) -> WalResult<Vec<ArwRestoredChunk>> {
        if writer.is_poisoned() || writer.schema_binding() != Some(self.schema) {
            return Err(invalid("unhealthy durable writer"));
        }
        let archive = self.replay_durable(
            region,
            &read_bytes(writer.active_base_path())?,
            writer.overlay(),
        )?;
        let palette = self.palette(&archive.terrain)?;
        type MappedSection = (Arc<CompactSection>, Arc<ChunkSection>);
        let mut mapped: BTreeMap<*const CompactSection, MappedSection> = BTreeMap::new();
        let mut result = Vec::with_capacity(archive.terrain.chunks.len());
        for chunk in archive.terrain.chunks {
            let coord = (chunk.cx, chunk.cz);
            let data = archive
                .durability
                .get(&coord)
                .ok_or(invalid("missing durable restore metadata"))?;
            let biome = *chunk
                .biome_sections
                .first()
                .and_then(|s| s.first())
                .ok_or(invalid("missing durable biome"))?;
            if chunk.biome_sections.iter().flatten().any(|&id| id != biome) {
                return Err(invalid("durable restore requires uniform biome"));
            }
            let name = archive
                .terrain
                .palettes
                .biomes
                .get(biome as usize)
                .ok_or(invalid("durable biome index"))?;
            let biome = self
                .official
                .biome_id(name)
                .ok_or(invalid("unknown durable biome"))?;
            let mut sections = Vec::with_capacity(chunk.block_sections.len());
            for section in chunk.block_sections {
                let id = Arc::as_ptr(&section);
                let resolved = match mapped.entry(id) {
                    std::collections::btree_map::Entry::Occupied(e) => Arc::clone(&e.get().1),
                    std::collections::btree_map::Entry::Vacant(e) => {
                        let decoded = match section.as_ref() {
                            CompactSection::Uniform(id) => {
                                ChunkSection::filled(BlockStateId(palette.states[*id as usize]))
                            }
                            CompactSection::Dense(cells) => {
                                ChunkSection::from_blocks(Box::new(std::array::from_fn(|i| {
                                    BlockStateId(palette.states[cells[i] as usize])
                                })))
                            }
                        };
                        let out = Arc::new(decoded);
                        e.insert((section, Arc::clone(&out)));
                        out
                    }
                };
                sections.push(resolved);
            }
            let mut block_entities = BTreeMap::new();
            for be in &data.block_entities {
                let value =
                    PersistedBlockEntity::decode_payload(be.payload_version, &be.payload_bytes)
                        .map_err(|_| invalid("durable BE restore payload"))?;
                let container = value
                    .container
                    .map(|c| SlotBox::from_restored(c.capacity, c.revision, c.slots))
                    .transpose()
                    .map_err(|_| invalid("durable SlotBox restore"))?;
                let restored = BlockEntityData::from_restored(
                    value.kind,
                    BlockEntityGen(be.generation),
                    value.nbt,
                    container,
                    value.container_rev,
                )
                .map_err(|_| invalid("durable BE restore"))?;
                block_entities.insert(local((be.x, be.y, be.z))?, restored);
            }
            result.push(ArwRestoredChunk {
                pos: ChunkPos::new(coord.0, coord.1),
                sections: sections.into_boxed_slice(),
                biome,
                block_entities,
                durability: data.meta,
            });
        }
        Ok(result)
    }
}
pub(super) fn mark_wire_neighbors(set: &mut BTreeSet<(i32, i32)>, coord: (i32, i32)) {
    for dx in -1..=1 {
        for dz in -1..=1 {
            if let (Some(x), Some(z)) = (coord.0.checked_add(dx), coord.1.checked_add(dz)) {
                set.insert((x, z));
            }
        }
    }
}
