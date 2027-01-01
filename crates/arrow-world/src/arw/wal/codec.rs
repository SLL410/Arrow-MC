use super::*;

pub(super) fn put(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    if bytes.len() > MAX_PAYLOAD.saturating_sub(out.len()) {
        return Err(WalError::Limit("payload"));
    }
    out.extend_from_slice(bytes);
    Ok(())
}
macro_rules! num{($out:expr,$($v:expr),+)=>{{$(put($out,&($v).to_le_bytes())?;)+}}}
pub(super) fn blob(out: &mut Vec<u8>, b: &[u8]) -> Result<()> {
    limit(b.len(), MAX_PAYLOAD, "blob")?;
    num!(out, b.len() as u32);
    put(out, b)
}
pub(super) fn payload(op: &WalOp) -> Result<Vec<u8>> {
    let mut v = Vec::new();
    let o = &mut v;
    match op {
        WalOp::SetBlock {
            cx,
            cz,
            lx,
            y,
            lz,
            block_state,
        } => {
            num!(o, *cx, *cz, *lx, *y, *lz);
            blob(o, block_state.as_bytes())?;
        }
        WalOp::SetBlockBatch {
            cx,
            cz,
            palette,
            edits,
        } => {
            num!(o, *cx, *cz, palette.len() as u32);
            for s in palette {
                blob(o, s.as_bytes())?;
            }
            num!(o, edits.len() as u32);
            for &(x, y, z, i) in edits {
                num!(o, x, y, z, i);
            }
        }
        WalOp::SetBlockId {
            cx,
            cz,
            lx,
            y,
            lz,
            state_id,
        } => {
            num!(o, *cx, *cz, *lx, *y, *lz, *state_id);
        }
        WalOp::SetBlockIdBatch {
            cx,
            cz,
            palette,
            edits,
        } => {
            let n = u32::try_from(palette.len()).map_err(|_| WalError::Limit("palette"))?;
            num!(o, *cx, *cz, n);
            for id in palette {
                num!(o, *id);
            }
            let n = u32::try_from(edits.len()).map_err(|_| WalError::Limit("batch"))?;
            num!(o, n);
            for &(x, y, z, i) in edits {
                num!(o, x, y, z, i);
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
            num!(o, *cx, *cz, *save_gen);
            put(o, content_hash)?;
            num!(o, block_palette.len() as u32);
            for state in block_palette {
                blob(o, state.as_bytes())?;
            }
            num!(o, block_edits.len() as u32);
            for edit in block_edits {
                num!(o, edit.x, edit.y, edit.z, edit.palette_index);
            }
            num!(o, be_changes.len() as u32);
            for change in be_changes {
                num!(o, change.x, change.y, change.z);
                match change.expected_gen {
                    None => num!(o, 0u8),
                    Some(generation) => num!(o, 1u8, generation),
                }
                match &change.postimage {
                    None => num!(o, 0u8),
                    Some(post) => {
                        num!(o, 1u8, post.generation, post.payload_version);
                        blob(o, post.kind.as_bytes())?;
                        blob(o, &post.payload_bytes)?;
                    }
                }
            }
        }
        WalOp::ReplaceChunkRaw { cx, cz, chunk_blob } => {
            num!(o, *cx, *cz);
            blob(o, chunk_blob)?;
        }
        WalOp::DeleteChunk { cx, cz } => {
            num!(o, *cx, *cz);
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
            num!(o, *cx, *cz, *x, *y, *z);
            blob(o, id.as_bytes())?;
            blob(o, nbt_bytes)?;
        }
        WalOp::RemoveBlockEntity { cx, cz, x, y, z } => {
            num!(o, *cx, *cz, *x, *y, *z);
        }
        WalOp::UpsertDisplay { id, entity_bytes } => {
            put(o, id)?;
            blob(o, entity_bytes)?;
        }
        WalOp::RemoveDisplay { id } => put(o, id)?,
        WalOp::Checkpoint {
            compacted_through_seq,
        } => {
            num!(o, *compacted_through_seq);
        }
    }
    Ok(v)
}
/// Encode the existing region WAL tag-12 payload, without its record
/// envelope. Coupled intent uses these same bytes and validates the
/// operation before publication; other tags are not accepted here.
pub fn encode_commit_chunk_delta_payload(op: &WalOp) -> WalResult<Vec<u8>> {
    let WalOp::CommitChunkDelta { cx, cz, .. } = op else {
        return invalid("expected tag12 payload");
    };
    op.validate(RegionCoord::from_chunk(*cx, *cz))?;
    payload(op)
}

/// Decode exactly one existing tag-12 payload. The embedded coordinates
/// determine its region; the caller still checks its own owner identity.
pub fn decode_commit_chunk_delta_payload(bytes: &[u8]) -> WalResult<WalOp> {
    limit(bytes.len(), MAX_PAYLOAD, "payload")?;
    let mut reader = Reader { left: bytes };
    let coord = RegionCoord::from_chunk(reader.i32()?, reader.i32()?);
    parse_payload(12, bytes, coord)
}

pub(super) struct Reader<'a> {
    pub(super) left: &'a [u8],
}
impl<'a> Reader<'a> {
    pub(super) fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let Some((a, b)) = self.left.split_at_checked(n) else {
            return corrupt("truncated payload");
        };
        self.left = b;
        Ok(a)
    }
    pub(super) fn fixed<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut a = [0; N];
        a.copy_from_slice(self.take(N)?);
        Ok(a)
    }
    pub(super) fn u8(&mut self) -> Result<u8> {
        Ok(self.fixed::<1>()?[0])
    }
    pub(super) fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.fixed()?))
    }
    pub(super) fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.fixed()?))
    }
    pub(super) fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.fixed()?))
    }
    pub(super) fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.fixed()?))
    }
    pub(super) fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.fixed()?))
    }
    pub(super) fn count(&mut self, cap: usize) -> Result<usize> {
        let n = self.u32()? as usize;
        limit(n, cap, "declared count")?;
        Ok(n)
    }
    pub(super) fn bytes(&mut self, cap: usize) -> Result<Vec<u8>> {
        let n = self.count(cap)?;
        Ok(self.take(n)?.to_vec())
    }
    pub(super) fn string(&mut self, cap: usize) -> Result<String> {
        let n = self.count(cap)?;
        let s =
            std::str::from_utf8(self.take(n)?).map_err(|_| WalError::Corrupt("invalid UTF-8"))?;
        text(s, cap)?;
        Ok(s.into())
    }
}
pub(super) fn parse_payload(tag: u8, b: &[u8], c: RegionCoord) -> Result<WalOp> {
    let r = &mut Reader { left: b };
    let op = match tag {
        1 => WalOp::SetBlock {
            cx: r.i32()?,
            cz: r.i32()?,
            lx: r.u8()?,
            y: r.i16()?,
            lz: r.u8()?,
            block_state: r.string(MAX_STATE_BYTES)?,
        },
        2 => {
            let cx = r.i32()?;
            let cz = r.i32()?;
            let n = r.count(MAX_PALETTE)?;
            if n > r.left.len() / 4 {
                return corrupt("palette length exceeds frame");
            }
            let mut palette = Vec::with_capacity(n);
            for _ in 0..n {
                palette.push(r.string(MAX_STATE_BYTES)?);
            }
            let n = r.count(MAX_BATCH)?;
            if n > r.left.len() / 6 {
                return corrupt("edit length exceeds frame");
            }
            let mut edits = Vec::with_capacity(n);
            for _ in 0..n {
                edits.push((r.u8()?, r.i16()?, r.u8()?, r.u16()?));
            }
            WalOp::SetBlockBatch {
                cx,
                cz,
                palette,
                edits,
            }
        }
        3 => WalOp::ReplaceChunkRaw {
            cx: r.i32()?,
            cz: r.i32()?,
            chunk_blob: r.bytes(MAX_PAYLOAD)?,
        },
        4 => WalOp::DeleteChunk {
            cx: r.i32()?,
            cz: r.i32()?,
        },
        5 => WalOp::SetBlockEntity {
            cx: r.i32()?,
            cz: r.i32()?,
            x: r.i32()?,
            y: r.i32()?,
            z: r.i32()?,
            id: r.string(256)?,
            nbt_bytes: r.bytes(MAX_PAYLOAD)?,
        },
        6 => WalOp::RemoveBlockEntity {
            cx: r.i32()?,
            cz: r.i32()?,
            x: r.i32()?,
            y: r.i32()?,
            z: r.i32()?,
        },
        7 => WalOp::UpsertDisplay {
            id: r.fixed()?,
            entity_bytes: r.bytes(MAX_PAYLOAD)?,
        },
        8 => WalOp::RemoveDisplay { id: r.fixed()? },
        9 => WalOp::Checkpoint {
            compacted_through_seq: r.u64()?,
        },
        10 => WalOp::SetBlockId {
            cx: r.i32()?,
            cz: r.i32()?,
            lx: r.u8()?,
            y: r.i16()?,
            lz: r.u8()?,
            state_id: r.u32()?,
        },
        11 => {
            let cx = r.i32()?;
            let cz = r.i32()?;
            let n = r.count(MAX_PALETTE)?;
            if n == 0 {
                return corrupt("empty palette");
            }
            if n > r.left.len() / 4 {
                return corrupt("palette length exceeds frame");
            }
            let mut palette = Vec::with_capacity(n);
            for _ in 0..n {
                palette.push(r.u32()?);
            }
            let n = r.count(MAX_BATCH)?;
            if n == 0 {
                return corrupt("empty batch");
            }
            if n > r.left.len() / 6 {
                return corrupt("edit length exceeds frame");
            }
            let mut edits = Vec::with_capacity(n);
            for _ in 0..n {
                edits.push((r.u8()?, r.i16()?, r.u8()?, r.u16()?));
            }
            WalOp::SetBlockIdBatch {
                cx,
                cz,
                palette,
                edits,
            }
        }
        12 => {
            let cx = r.i32()?;
            let cz = r.i32()?;
            let save_gen = r.u64()?;
            let content_hash = r.fixed()?;
            let n = r.count(MAX_PALETTE)?;
            if n > r.left.len() / 5 {
                return corrupt("delta palette length exceeds frame");
            }
            let mut block_palette = Vec::with_capacity(n);
            for _ in 0..n {
                block_palette.push(r.string(MAX_STATE_BYTES)?);
            }
            let n = r.count(MAX_BATCH)?;
            if n > r.left.len() / 8 {
                return corrupt("delta edit length exceeds frame");
            }
            let mut block_edits = Vec::with_capacity(n);
            for _ in 0..n {
                block_edits.push(WalBlockEdit {
                    x: r.u8()?,
                    y: r.i16()?,
                    z: r.u8()?,
                    palette_index: r.u32()?,
                });
            }
            let n = r.count(MAX_BATCH)?;
            if n > r.left.len() / 6 {
                return corrupt("delta BE length exceeds frame");
            }
            let mut be_changes = Vec::with_capacity(n);
            for _ in 0..n {
                let x = r.u8()?;
                let y = r.i16()?;
                let z = r.u8()?;
                let expected_gen = match r.u8()? {
                    0 => None,
                    1 => Some(r.u64()?),
                    _ => return corrupt("delta expected BE generation option"),
                };
                let postimage = match r.u8()? {
                    0 => None,
                    1 => Some(WalBlockEntityRecord {
                        generation: r.u64()?,
                        payload_version: r.u16()?,
                        kind: r.string(256)?,
                        payload_bytes: r.bytes(MAX_PAYLOAD)?,
                    }),
                    _ => return corrupt("delta BE postimage option"),
                };
                be_changes.push(WalBlockEntityChange {
                    x,
                    y,
                    z,
                    expected_gen,
                    postimage,
                });
            }
            WalOp::CommitChunkDelta {
                cx,
                cz,
                save_gen,
                content_hash,
                block_palette,
                block_edits,
                be_changes,
            }
        }
        _ => return corrupt("unknown WAL tag"),
    };
    if !r.left.is_empty() {
        return corrupt("trailing op bytes");
    }
    op.validate(c)?;
    Ok(op)
}
pub(super) fn header(c: RegionCoord) -> Vec<u8> {
    let mut v = b"ARWWAL01".to_vec();
    v.extend(1u16.to_le_bytes());
    v.extend(0u16.to_le_bytes());
    v.extend(c.rx.to_le_bytes());
    v.extend(c.rz.to_le_bytes());
    v
}
pub(super) fn wal_header_len(schema: Option<WalSchemaBinding>) -> usize {
    if schema.is_some() {
        WAL_HEADER_V2_LEN
    } else {
        WAL_HEADER_LEN
    }
}
pub(super) fn bound_header(c: RegionCoord, schema: Option<WalSchemaBinding>) -> Vec<u8> {
    match schema {
        None => header(c),
        Some(schema) => {
            let mut v = Vec::with_capacity(WAL_HEADER_V2_LEN);
            v.extend(b"ARWWAL02");
            v.extend(2u16.to_le_bytes());
            v.extend(0u16.to_le_bytes());
            v.extend(c.rx.to_le_bytes());
            v.extend(c.rz.to_le_bytes());
            v.extend(schema.data_version.to_le_bytes());
            v.extend(schema.palette_hash);
            v
        }
    }
}
pub(super) fn read_wal_schema(wal: &mut File, c: RegionCoord) -> Result<Option<WalSchemaBinding>> {
    let prefix = read_exact_at(wal, 0, WAL_HEADER_LEN)?;
    if prefix == header(c) {
        return Ok(None);
    }
    let mut r = Reader { left: &prefix };
    if r.take(8)? != b"ARWWAL02"
        || r.u16()? != 2
        || r.u16()? != 0
        || r.i32()? != c.rx
        || r.i32()? != c.rz
    {
        return corrupt("WAL header magic/version/flags/region");
    }
    let suffix = read_exact_at(
        wal,
        WAL_HEADER_LEN as u64,
        WAL_HEADER_V2_LEN - WAL_HEADER_LEN,
    )?;
    let mut r = Reader { left: &suffix };
    Ok(Some(WalSchemaBinding {
        data_version: r.u32()?,
        palette_hash: r.fixed()?,
    }))
}
pub(super) fn ack_header(c: RegionCoord, g: u64) -> Vec<u8> {
    let mut v = b"ARWACK01".to_vec();
    v.extend(g.to_le_bytes());
    v.extend(c.rx.to_le_bytes());
    v.extend(c.rz.to_le_bytes());
    v
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalRecord {
    pub seq: u64,
    pub op: WalOp,
}
pub(super) fn encode_record(c: RegionCoord, rec: &WalRecord) -> Result<Vec<u8>> {
    rec.op.validate(c)?;
    if rec.seq == 0 {
        return invalid("zero seq");
    }
    let p = payload(&rec.op)?;
    let mut v = Vec::with_capacity(REC_OVERHEAD + p.len());
    v.extend(rec.seq.to_le_bytes());
    v.push(rec.op.tag());
    v.extend((p.len() as u32).to_le_bytes());
    v.extend(p);
    let crc = crc32(&v);
    v.extend(crc.to_le_bytes());
    Ok(v)
}
pub(super) fn decode_record(c: RegionCoord, b: &[u8]) -> Result<WalRecord> {
    if b.len() < REC_OVERHEAD {
        return corrupt("short record");
    }
    let mut r = Reader { left: b };
    let seq = r.u64()?;
    let tag = r.u8()?;
    let n = r.count(MAX_PAYLOAD)?;
    let p = r.take(n)?;
    let expected = r.u32()?;
    if !r.left.is_empty() || seq == 0 || crc32(&b[..b.len() - 4]) != expected {
        return corrupt("record CRC/size/sequence");
    }
    Ok(WalRecord {
        seq,
        op: parse_payload(tag, p, c)?,
    })
}
pub(super) fn receipt(seq: u64, end: u64, b: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(ACK_LEN);
    v.extend(seq.to_le_bytes());
    v.extend(end.to_le_bytes());
    v.extend(sha(b));
    let crc = crc32(&v);
    v.extend(crc.to_le_bytes());
    v
}
pub(super) fn read_exact_at(f: &mut File, off: u64, n: usize) -> Result<Vec<u8>> {
    f.seek(SeekFrom::Start(off))?;
    let mut b = vec![0; n];
    f.read_exact(&mut b)?;
    Ok(b)
}
