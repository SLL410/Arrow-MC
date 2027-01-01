use super::*;

pub type LocalBlockEdits = BTreeMap<(u8, i16, u8), String>;
pub type LocalBlockIdEdits = BTreeMap<(u8, i16, u8), u32>;
pub type BlockEntityEdit = Option<(String, Vec<u8>)>;
pub type DurableBlockEntityEdits = BTreeMap<(u8, i16, u8), Option<WalBlockEntityRecord>>;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegionWalOverlay {
    pub block_edits: BTreeMap<(i32, i32), LocalBlockEdits>,
    /// Latest integer block edits; never reinterpret an ID as a text state.
    /// Ordered records remain the authoritative replay journal.
    pub block_id_edits: BTreeMap<(i32, i32), LocalBlockIdEdits>,
    pub replaced_chunks: BTreeMap<(i32, i32), Vec<u8>>,
    pub deleted_chunks: BTreeSet<(i32, i32)>,
    pub block_entity_edits: BTreeMap<(i32, i32, i32), BlockEntityEdit>,
    /// Latest tag-12 metadata and explicit BE postimages/tombstones. High
    /// water is WAL-only until combined with the immutable base metadata.
    pub chunk_durability: BTreeMap<(i32, i32), ChunkDurabilityMeta>,
    pub durable_block_entity_edits: BTreeMap<(i32, i32), DurableBlockEntityEdits>,
    pub display_edits: BTreeMap<[u8; 16], Option<Vec<u8>>>,
    /// Counts ordered post-checkpoint operations, not distinct positions.
    pub pending_edit_count: usize,
    pub last_seq: u64,
    pub compacted_through_seq: u64,
    /// Authoritative ordered replay. Collapsed maps are acceleration views,
    /// not permission to reorder block/BE/display operations. Native raw
    /// chunk replacement covers block/biome/BE; display stream independent.
    /// If native semantics include implicit removal, execute exact ordered
    /// effects; encode explicit display moves/removals and validate ownership.
    pub ordered_records: Vec<WalRecord>,
    pub(super) expanded_cost: u64,
    pub(super) schema: Option<WalSchemaBinding>,
}
// Serialized byte caps alone miss palette expansion (one 4KiB state
// repeated 98k times). Charge ordered payload + collapsed view allocations
// conservatively per edit, including duplicate writes; force compaction
// before this cap. This is not a claim of allocator-exact RSS.
pub(super) fn op_cost(op: &WalOp) -> u64 {
    let add = |n: usize| n as u64;
    match op {
        WalOp::SetBlock { block_state, .. } => 256 + 2 * add(block_state.len()),
        WalOp::SetBlockBatch { palette, edits, .. } => {
            let mut n = 256u64;
            for s in palette {
                n = n.saturating_add(64 + add(s.len()));
            }
            for &(_, _, _, id) in edits {
                let size = palette
                    .get(usize::from(id))
                    .map_or(u64::MAX, |s| add(s.len()));
                n = n.saturating_add(160).saturating_add(size);
            }
            n
        }
        WalOp::SetBlockId { .. } => 256,
        WalOp::SetBlockIdBatch { palette, edits, .. } => 256u64
            .saturating_add(4 * add(palette.len()))
            .saturating_add(164 * add(edits.len())),
        WalOp::CommitChunkDelta {
            block_palette,
            block_edits,
            be_changes,
            ..
        } => {
            let mut n = 384u64;
            for state in block_palette {
                n = n.saturating_add(64 + add(state.len()));
            }
            for edit in block_edits {
                let size = block_palette
                    .get(edit.palette_index as usize)
                    .map_or(u64::MAX, |s| add(s.len()));
                n = n.saturating_add(192).saturating_add(size);
            }
            for change in be_changes {
                n = n.saturating_add(256);
                if let Some(post) = &change.postimage {
                    n = n
                        .saturating_add(2 * (add(post.kind.len()) + add(post.payload_bytes.len())));
                }
            }
            n
        }
        WalOp::ReplaceChunkRaw { chunk_blob, .. } => 256 + 2 * add(chunk_blob.len()),
        WalOp::SetBlockEntity { id, nbt_bytes, .. } => {
            256 + 2 * (add(id.len()) + add(nbt_bytes.len()))
        }
        WalOp::UpsertDisplay { entity_bytes, .. } => 256 + 2 * add(entity_bytes.len()),
        _ => 256,
    }
}
impl RegionWalOverlay {
    pub fn expanded_cost(&self) -> u64 {
        self.expanded_cost
    }
    pub(super) fn at(through: u64, schema: Option<WalSchemaBinding>) -> Self {
        Self {
            last_seq: through,
            compacted_through_seq: through,
            schema,
            ..Default::default()
        }
    }
    pub(super) fn precheck(&self, op: &WalOp) -> Result<()> {
        let edited = match op {
            WalOp::SetBlock { cx, cz, .. }
            | WalOp::SetBlockBatch { cx, cz, .. }
            | WalOp::SetBlockId { cx, cz, .. }
            | WalOp::SetBlockIdBatch { cx, cz, .. }
            | WalOp::CommitChunkDelta { cx, cz, .. }
            | WalOp::SetBlockEntity { cx, cz, .. }
            | WalOp::RemoveBlockEntity { cx, cz, .. } => Some((*cx, *cz)),
            _ => None,
        };
        if edited.is_some_and(|k| self.deleted_chunks.contains(&k)) {
            return invalid("edit deleted chunk without replacement");
        }
        if matches!(op, WalOp::Checkpoint { .. }) {
            return invalid("checkpoint reserved for compactor");
        }
        if let WalOp::CommitChunkDelta {
            cx, cz, save_gen, ..
        } = op
            && self
                .chunk_durability
                .get(&(*cx, *cz))
                .is_some_and(|meta| meta.save_gen >= *save_gen)
        {
            return invalid("nonincreasing chunk save generation");
        }
        if self.expanded_cost.saturating_add(op_cost(op)) > MAX_OVERLAY_EXPANDED {
            return Err(WalError::Limit("overlay expansion; compact/backpressure"));
        }
        Ok(())
    }
    pub(super) fn clear_chunk_views(&mut self, cx: i32, cz: i32) {
        self.block_edits.remove(&(cx, cz));
        self.block_id_edits.remove(&(cx, cz));
        self.block_entity_edits
            .retain(|&(x, _, z), _| x.div_euclid(16) != cx || z.div_euclid(16) != cz);
        self.chunk_durability.remove(&(cx, cz));
        self.durable_block_entity_edits.remove(&(cx, cz));
    }
    pub(super) fn apply_block_text(&mut self, chunk: (i32, i32), pos: (u8, i16, u8), state: &str) {
        if let Some(ids) = self.block_id_edits.get_mut(&chunk) {
            ids.remove(&pos);
        }
        self.block_edits
            .entry(chunk)
            .or_default()
            .insert(pos, state.to_owned());
    }
    pub(super) fn apply_block_id(&mut self, chunk: (i32, i32), pos: (u8, i16, u8), state_id: u32) {
        if let Some(states) = self.block_edits.get_mut(&chunk) {
            states.remove(&pos);
        }
        self.block_id_edits
            .entry(chunk)
            .or_default()
            .insert(pos, state_id);
    }
    pub(super) fn apply(&mut self, r: WalRecord) {
        match &r.op {
            WalOp::SetBlock {
                cx,
                cz,
                lx,
                y,
                lz,
                block_state,
            } => self.apply_block_text((*cx, *cz), (*lx, *y, *lz), block_state),
            WalOp::SetBlockBatch {
                cx,
                cz,
                palette,
                edits,
            } => {
                for &(x, y, z, i) in edits {
                    self.apply_block_text((*cx, *cz), (x, y, z), &palette[usize::from(i)]);
                }
            }
            WalOp::SetBlockId {
                cx,
                cz,
                lx,
                y,
                lz,
                state_id,
            } => self.apply_block_id((*cx, *cz), (*lx, *y, *lz), *state_id),
            WalOp::SetBlockIdBatch {
                cx,
                cz,
                palette,
                edits,
            } => {
                for &(x, y, z, i) in edits {
                    self.apply_block_id((*cx, *cz), (x, y, z), palette[usize::from(i)]);
                }
            }
            WalOp::CommitChunkDelta {
                cx,
                cz,
                save_gen,
                content_hash,
                block_palette,
                block_edits,
                be_changes,
            } => {
                let coord = (*cx, *cz);
                for edit in block_edits {
                    self.apply_block_text(
                        coord,
                        (edit.x, edit.y, edit.z),
                        &block_palette[edit.palette_index as usize],
                    );
                }
                let mut high = self
                    .chunk_durability
                    .get(&coord)
                    .map_or(0, |meta| meta.be_gen_high_water);
                for change in be_changes {
                    high = high.max(change.expected_gen.unwrap_or(0));
                    if let Some(post) = &change.postimage {
                        high = high.max(post.generation);
                    }
                    self.durable_block_entity_edits
                        .entry(coord)
                        .or_default()
                        .insert((change.x, change.y, change.z), change.postimage.clone());
                }
                self.chunk_durability.insert(
                    coord,
                    ChunkDurabilityMeta {
                        save_gen: *save_gen,
                        last_input_sha256: *content_hash,
                        be_gen_high_water: high,
                    },
                );
            }
            WalOp::ReplaceChunkRaw { cx, cz, chunk_blob } => {
                self.clear_chunk_views(*cx, *cz);
                self.deleted_chunks.remove(&(*cx, *cz));
                self.replaced_chunks.insert((*cx, *cz), chunk_blob.clone());
            }
            WalOp::DeleteChunk { cx, cz } => {
                self.clear_chunk_views(*cx, *cz);
                self.replaced_chunks.remove(&(*cx, *cz));
                self.deleted_chunks.insert((*cx, *cz));
            }
            WalOp::SetBlockEntity {
                x,
                y,
                z,
                id,
                nbt_bytes,
                ..
            } => {
                self.block_entity_edits
                    .insert((*x, *y, *z), Some((id.clone(), nbt_bytes.clone())));
            }
            WalOp::RemoveBlockEntity { x, y, z, .. } => {
                self.block_entity_edits.insert((*x, *y, *z), None);
            }
            WalOp::UpsertDisplay { id, entity_bytes } => {
                self.display_edits.insert(*id, Some(entity_bytes.clone()));
            }
            WalOp::RemoveDisplay { id } => {
                self.display_edits.insert(*id, None);
            }
            WalOp::Checkpoint { .. } => return, // never called for checkpoints
        }
        self.expanded_cost = self.expanded_cost.saturating_add(op_cost(&r.op));
        self.last_seq = r.seq;
        self.ordered_records.push(r);
        self.pending_edit_count = self.ordered_records.len();
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalReplayReport {
    /// Includes rotated leading checkpoint, if present.
    pub valid_records: usize,
    pub last_seq: u64,
    pub compacted_through_seq: u64,
    pub truncated_tail_bytes: usize,
    pub corrupt_tail_detected: bool,
}
#[derive(Debug, Clone)]
pub struct CompactionPlan {
    pub generation: u64,
    pub snapshot_through_seq: u64,
    pub base_sha256: Hash,
    pub overlay: Arc<RegionWalOverlay>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionResult {
    pub generation: u64,
    pub compacted_through_seq: u64,
    pub last_seq: u64,
    pub retained_records: usize,
    pub active_base_path: PathBuf,
    pub active_wal_path: PathBuf,
}
/// This adapter is mandatory, not default allow. Validate actual ARW
/// region/registry/full chunk and BE NBT, display ownership (opaque bytes/UUID
/// alone cannot prove region), existing chunk semantics and ordered state.
/// validate_compaction must independently verify new archive is the old base
/// plus EXACT plan.overlay.ordered_records through S, including all opaque data;
/// hashing supplied bytes alone cannot establish semantic equivalence.
/// No side effects or external network access in validation.
pub trait WalValidation: Send + Sync {
    /// The schema binding is supplied by the owner. The default proves
    /// membership in the current generated registry, not the hash's lineage.
    fn validate_block_state_id(&self, _schema: WalSchemaBinding, state_id: u32) -> WalResult<()> {
        if crate::block_props::try_block_meta(state_id).is_some() {
            Ok(())
        } else {
            invalid("unregistered block state id")
        }
    }
    fn validate_base_bytes(&self, coord: RegionCoord, bytes: &[u8]) -> Result<()>;
    fn validate_base_file(&self, coord: RegionCoord, path: &Path) -> Result<()>;
    fn validate_op(
        &self,
        coord: RegionCoord,
        base: &Path,
        overlay: &RegionWalOverlay,
        op: &WalOp,
    ) -> Result<()>;
    fn validate_compaction(
        &self,
        coord: RegionCoord,
        old_base: &Path,
        plan: &CompactionPlan,
        new_bytes: &[u8],
    ) -> Result<()>;
}
