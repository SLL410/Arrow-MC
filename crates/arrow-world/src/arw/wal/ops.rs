use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalBlockEdit {
    pub x: u8,
    pub y: i16,
    pub z: u8,
    pub palette_index: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalBlockEntityRecord {
    pub kind: String,
    pub generation: u64,
    pub payload_version: u16,
    pub payload_bytes: Vec<u8>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalBlockEntityChange {
    pub x: u8,
    pub y: i16,
    pub z: u8,
    pub expected_gen: Option<u64>,
    pub postimage: Option<WalBlockEntityRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WalOp {
    SetBlock {
        cx: i32,
        cz: i32,
        lx: u8,
        y: i16,
        lz: u8,
        block_state: String,
    },
    SetBlockBatch {
        cx: i32,
        cz: i32,
        palette: Vec<String>,
        edits: Vec<(u8, i16, u8, u16)>,
    },
    ReplaceChunkRaw {
        cx: i32,
        cz: i32,
        chunk_blob: Vec<u8>,
    },
    DeleteChunk {
        cx: i32,
        cz: i32,
    },
    SetBlockEntity {
        cx: i32,
        cz: i32,
        x: i32,
        y: i32,
        z: i32,
        id: String,
        nbt_bytes: Vec<u8>,
    },
    RemoveBlockEntity {
        cx: i32,
        cz: i32,
        x: i32,
        y: i32,
        z: i32,
    },
    UpsertDisplay {
        id: [u8; 16],
        entity_bytes: Vec<u8>,
    },
    RemoveDisplay {
        id: [u8; 16],
    },
    Checkpoint {
        compacted_through_seq: u64,
    },
    SetBlockId {
        cx: i32,
        cz: i32,
        lx: u8,
        y: i16,
        lz: u8,
        state_id: u32,
    },
    SetBlockIdBatch {
        cx: i32,
        cz: i32,
        palette: Vec<u32>,
        edits: Vec<(u8, i16, u8, u16)>,
    },
    // Schema-bound atomic chunk metadata, block postimages and BE CAS.
    CommitChunkDelta {
        cx: i32,
        cz: i32,
        save_gen: u64,
        content_hash: Hash,
        block_palette: Vec<String>,
        block_edits: Vec<WalBlockEdit>,
        be_changes: Vec<WalBlockEntityChange>,
    },
}
pub(super) fn chunk(c: RegionCoord, cx: i32, cz: i32) -> Result<()> {
    if RegionCoord::from_chunk(cx, cz) != c {
        return invalid("chunk outside region");
    }
    Ok(())
}
pub(super) fn local(lx: u8, y: i16, lz: u8) -> Result<()> {
    if lx >= 16 || lz >= 16 || !(-64..=319).contains(&y) {
        return invalid("block coordinates");
    }
    Ok(())
}
pub(super) fn be_pos(cx: i32, cz: i32, x: i32, y: i32, z: i32) -> Result<()> {
    if x.div_euclid(16) != cx || z.div_euclid(16) != cz || !(-64..=319).contains(&y) {
        return invalid("block entity position/chunk mismatch");
    }
    Ok(())
}
pub(super) fn text(s: &str, cap: usize) -> Result<()> {
    limit(s.len(), cap, "string")?;
    if s.is_empty() || s.chars().any(char::is_control) {
        return invalid("invalid identifier/state text");
    }
    Ok(())
}
pub(super) fn nonempty(b: &[u8]) -> Result<()> {
    limit(b.len(), MAX_PAYLOAD, "blob")?;
    if b.is_empty() {
        return invalid("empty opaque blob");
    }
    Ok(())
}
impl WalOp {
    pub(super) fn requires_schema(&self) -> bool {
        matches!(
            self,
            Self::SetBlockId { .. } | Self::SetBlockIdBatch { .. } | Self::CommitChunkDelta { .. }
        )
    }
    pub fn tag(&self) -> u8 {
        match self {
            Self::SetBlock { .. } => 1,
            Self::SetBlockBatch { .. } => 2,
            Self::ReplaceChunkRaw { .. } => 3,
            Self::DeleteChunk { .. } => 4,
            Self::SetBlockEntity { .. } => 5,
            Self::RemoveBlockEntity { .. } => 6,
            Self::UpsertDisplay { .. } => 7,
            Self::RemoveDisplay { .. } => 8,
            Self::Checkpoint { .. } => 9,
            Self::SetBlockId { .. } => 10,
            Self::SetBlockIdBatch { .. } => 11,
            Self::CommitChunkDelta { .. } => 12,
        }
    }
    pub fn validate(&self, c: RegionCoord) -> Result<()> {
        match self {
            Self::SetBlock {
                cx,
                cz,
                lx,
                y,
                lz,
                block_state,
            } => {
                chunk(c, *cx, *cz)?;
                local(*lx, *y, *lz)?;
                text(block_state, MAX_STATE_BYTES)
            }
            Self::SetBlockBatch {
                cx,
                cz,
                palette,
                edits,
            } => {
                chunk(c, *cx, *cz)?;
                limit(palette.len(), MAX_PALETTE, "palette")?;
                limit(edits.len(), MAX_BATCH, "batch")?;
                if palette.is_empty() || edits.is_empty() {
                    return invalid("empty batch");
                }
                for s in palette {
                    text(s, MAX_STATE_BYTES)?;
                }
                for &(x, y, z, i) in edits {
                    local(x, y, z)?;
                    if usize::from(i) >= palette.len() {
                        return invalid("palette index");
                    }
                }
                Ok(())
            }
            Self::SetBlockId {
                cx, cz, lx, y, lz, ..
            } => {
                chunk(c, *cx, *cz)?;
                local(*lx, *y, *lz)
            }
            Self::SetBlockIdBatch {
                cx,
                cz,
                palette,
                edits,
            } => {
                chunk(c, *cx, *cz)?;
                limit(palette.len(), MAX_PALETTE, "palette")?;
                limit(edits.len(), MAX_BATCH, "batch")?;
                if palette.is_empty() || edits.is_empty() {
                    return invalid("empty batch");
                }
                for &(x, y, z, i) in edits {
                    local(x, y, z)?;
                    if usize::from(i) >= palette.len() {
                        return invalid("palette index");
                    }
                }
                Ok(())
            }
            Self::CommitChunkDelta {
                cx,
                cz,
                save_gen,
                block_palette,
                block_edits,
                be_changes,
                ..
            } => {
                chunk(c, *cx, *cz)?;
                if *save_gen == 0 {
                    return invalid("zero chunk save generation");
                }
                validate_delta(block_palette, block_edits, be_changes)
            }
            Self::ReplaceChunkRaw { cx, cz, chunk_blob } => {
                chunk(c, *cx, *cz)?;
                nonempty(chunk_blob)
            }
            Self::DeleteChunk { cx, cz } => chunk(c, *cx, *cz),
            Self::SetBlockEntity {
                cx,
                cz,
                x,
                y,
                z,
                id,
                nbt_bytes,
            } => {
                chunk(c, *cx, *cz)?;
                be_pos(*cx, *cz, *x, *y, *z)?;
                text(id, 256)?;
                nonempty(nbt_bytes)
            }
            Self::RemoveBlockEntity { cx, cz, x, y, z } => {
                chunk(c, *cx, *cz)?;
                be_pos(*cx, *cz, *x, *y, *z)
            }
            Self::UpsertDisplay { entity_bytes, .. } => nonempty(entity_bytes),
            Self::RemoveDisplay { .. } | Self::Checkpoint { .. } => Ok(()),
        }
    }
    /// Exact framed byte charge including the existing 17-byte record header/CRC.
    pub fn encoded_record_len(&self, region: RegionCoord) -> WalResult<u64> {
        self.validate(region)?;
        Ok((REC_OVERHEAD + payload(self)?.len()) as u64)
    }
    /// Same conservative retained expansion charge used by writer admission.
    pub fn expanded_cost(&self) -> u64 {
        op_cost(self)
    }
}
pub(super) fn validate_delta(
    palette: &[String],
    edits: &[WalBlockEdit],
    changes: &[WalBlockEntityChange],
) -> Result<()> {
    limit(palette.len(), MAX_PALETTE, "delta palette")?;
    limit(edits.len(), MAX_BATCH, "delta edits")?;
    limit(changes.len(), MAX_BATCH, "delta BE changes")?;
    let mut names = BTreeSet::new();
    // cx/cz, save_gen, hash and three u32 counts. All steps stay under
    // MAX_PAYLOAD, so the subsequent encoding cannot allocate an oversized frame.
    let mut bytes = 60usize;
    for name in palette {
        text(name, MAX_STATE_BYTES)?;
        if !names.insert(name) {
            return invalid("duplicate delta palette state");
        }
        bytes = bytes
            .checked_add(4 + name.len())
            .ok_or(WalError::Limit("delta payload"))?;
    }
    let mut seen = BTreeSet::new();
    for edit in edits {
        local(edit.x, edit.y, edit.z)?;
        if edit.palette_index as usize >= palette.len() || !seen.insert((edit.x, edit.y, edit.z)) {
            return invalid("delta duplicate cell or palette index");
        }
    }
    bytes = bytes
        .checked_add(8 * edits.len())
        .ok_or(WalError::Limit("delta payload"))?;
    seen.clear();
    for change in changes {
        local(change.x, change.y, change.z)?;
        if !seen.insert((change.x, change.y, change.z)) || change.expected_gen == Some(0) {
            return invalid("delta duplicate BE cell or zero expected generation");
        }
        let mut size = 6 + 8 * usize::from(change.expected_gen.is_some());
        if let Some(post) = &change.postimage {
            text(&post.kind, 256)?;
            limit(post.payload_bytes.len(), MAX_PAYLOAD, "durable BE payload")?;
            if post.generation == 0 || post.payload_version == 0 {
                return invalid("zero durable BE generation/version");
            }
            size = size
                .checked_add(18 + post.kind.len() + post.payload_bytes.len())
                .ok_or(WalError::Limit("delta BE payload"))?;
        }
        bytes = bytes
            .checked_add(size)
            .ok_or(WalError::Limit("delta payload"))?;
        limit(bytes, MAX_PAYLOAD, "delta payload")?;
    }
    limit(bytes, MAX_PAYLOAD, "delta payload")
}
