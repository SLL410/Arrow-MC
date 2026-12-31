#![forbid(unsafe_code)]
//! ARWWAL01/ARWWAL02. All integer fields LE. V1 header is 20 bytes; V2 binds schema in 56 bytes.
//! Single process-exclusive region lease (std File::try_lock, Rust >=1.89).
//! Directory must be private to cooperating owners; no hostile concurrent
//! filesystem mutation. Local storage must honor durable file+directory sync.
//! ACK sidecar records the durable committed prefix: WAL sync THEN receipt
//! sync THEN return Ok(seq). Uncertain IO poisons writer; reopen, reconcile.
//! Recovery never discards an acknowledged corrupt record. Complete CRC-bad
//! last record is truncatable only outside the proven ACK prefix and only
//! if framing proves a single trailing attempted record. No magic scanning.
//! Generation manifest is the commit point; never remove/overwrite old base
//! or WAL before publication. Legacy names are logical paths/gen0 only.
//! Old data generations retained until separately authorized verified GC.
//! Arbitrary post-sync disk loss/receipt truncation is not a power-loss
//! model; cannot prove durability if storage violates sync. Quarantine on
//! detected durable corruption. No implicit fallback to older generations.
//! Readers MUST resolve active generation, not open canonical stale gen0.
use std::{
    collections::{BTreeMap,BTreeSet},fs::{self,File,OpenOptions},
    io::{self,Read,Seek,SeekFrom,Write},path::{Path,PathBuf},
    sync::{Arc,Mutex},time::{SystemTime,UNIX_EPOCH},
};
use serde::{Deserialize,Serialize};
use sha2::{Digest,Sha256};
use thiserror::Error;
use super::{crc::crc32,v2::ChunkDurabilityMeta};
pub const WAL_HEADER_LEN:usize=20;
const WAL_HEADER_V2_LEN:usize=56;
pub const MAX_PAYLOAD:usize=16*1024*1024;
const REC_HEAD:usize=13;
const REC_OVERHEAD:usize=17;
const ACK_HEADER:usize=24;
const ACK_LEN:usize=52;
const MAX_WAL_BYTES:u64=128*1024*1024;
const MAX_RECORDS:usize=262_144;
const MAX_OVERLAY_EXPANDED:u64=256*1024*1024; // conservative owned-data/work budget, not measured RSS
const MAX_DIRECTORY_ENTRIES:usize=1_048_576;
const MAX_BASE_BYTES:u64=2*1024*1024*1024;
const MAX_MANIFEST_BYTES:u64=8192;
const MAX_GENERATIONS:u64=4096;
const MAX_PALETTE:usize=65_536;
const MAX_BATCH:usize=16*16*384;
const MAX_STATE_BYTES:usize=4096;
pub type Hash=[u8;32];
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalSchemaBinding {
    pub data_version: u32,
    pub palette_hash: Hash,
}
#[derive(Debug,Error)]
pub enum WalError{
    #[error("IO: {0}")]Io(#[from]io::Error),
    #[error("invalid WAL operation: {0}")]Invalid(&'static str),
    #[error("corrupt region; quarantine, do not silently fall back: {0}")]Corrupt(&'static str),
    #[error("bounded WAL capacity; compact/backpressure: {0}")]Limit(&'static str),
    #[error("region lease unavailable: {0}")]Lease(String),
    #[error("missing or incompatible generation manifest")]MissingManifest,
    #[error("compaction conflict: {0}")]Conflict(&'static str),
    #[error("commit outcome uncertain; writer poisoned, reopen: {0}")]Uncertain(String),
    #[error("writer poisoned; reopen")]Poisoned,
    #[error("durable directory barrier unavailable: {0}")]DurabilityUnavailable(&'static str),
    #[error("WAL schema/palette upgrade requires replaying and compacting existing WAL first")]
    SchemaUpgradeRequiresCompaction,
}
pub type WalResult<T>=std::result::Result<T,WalError>;
type Result<T>=WalResult<T>;
fn sha(b:&[u8])->Hash{Sha256::digest(b).into()}
fn invalid<T>(s:&'static str)->Result<T>{Err(WalError::Invalid(s))}
fn corrupt<T>(s:&'static str)->Result<T>{Err(WalError::Corrupt(s))}
fn limit(n:usize,m:usize,s:&'static str)->Result<()>{if n>m{Err(WalError::Limit(s))}else{Ok(())}}

#[derive(Debug,Clone,Copy,PartialEq,Eq,PartialOrd,Ord,Hash,Serialize,Deserialize)]
pub struct RegionCoord{pub rx:i32,pub rz:i32}
impl RegionCoord{pub fn from_chunk(cx:i32,cz:i32)->Self{Self{rx:cx.div_euclid(32),rz:cz.div_euclid(32)}}}
fn stem(c:RegionCoord)->String{format!("r.{}.{}",c.rx,c.rz)}
pub fn region_arw_path(dir:&Path,c:RegionCoord)->PathBuf{dir.join(format!("{}.arw",stem(c)))}
pub fn region_wal_path(dir:&Path,c:RegionCoord)->PathBuf{dir.join(format!("{}.arw.wal",stem(c)))}
#[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize)]
pub struct WalBlockEdit { pub x:u8,pub y:i16,pub z:u8,pub palette_index:u32 }
#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize)]
pub struct WalBlockEntityRecord { pub kind:String,pub generation:u64,pub payload_version:u16,pub payload_bytes:Vec<u8> }
#[derive(Debug,Clone,PartialEq,Eq,Serialize,Deserialize)]
pub struct WalBlockEntityChange {
    pub x:u8,pub y:i16,pub z:u8,pub expected_gen:Option<u64>,pub postimage:Option<WalBlockEntityRecord>,
}

#[derive(Debug,Clone,PartialEq,Eq)]
pub enum WalOp{
    SetBlock{cx:i32,cz:i32,lx:u8,y:i16,lz:u8,block_state:String},
    SetBlockBatch{cx:i32,cz:i32,palette:Vec<String>,edits:Vec<(u8,i16,u8,u16)>},
    ReplaceChunkRaw{cx:i32,cz:i32,chunk_blob:Vec<u8>},
    DeleteChunk{cx:i32,cz:i32},
    SetBlockEntity{cx:i32,cz:i32,x:i32,y:i32,z:i32,id:String,nbt_bytes:Vec<u8>},
    RemoveBlockEntity{cx:i32,cz:i32,x:i32,y:i32,z:i32},
    UpsertDisplay{id:[u8;16],entity_bytes:Vec<u8>},
    RemoveDisplay{id:[u8;16]},
    Checkpoint{compacted_through_seq:u64},
    SetBlockId{cx:i32,cz:i32,lx:u8,y:i16,lz:u8,state_id:u32},
    SetBlockIdBatch{cx:i32,cz:i32,palette:Vec<u32>,edits:Vec<(u8,i16,u8,u16)>},
    // Schema-bound atomic chunk metadata, block postimages and BE CAS.
    CommitChunkDelta{cx:i32,cz:i32,save_gen:u64,content_hash:Hash,block_palette:Vec<String>,
        block_edits:Vec<WalBlockEdit>,be_changes:Vec<WalBlockEntityChange>},
}
fn chunk(c:RegionCoord,cx:i32,cz:i32)->Result<()>{if RegionCoord::from_chunk(cx,cz)!=c{return invalid("chunk outside region");}Ok(())}
fn local(lx:u8,y:i16,lz:u8)->Result<()>{if lx>=16||lz>=16||!(-64..=319).contains(&y){return invalid("block coordinates");}Ok(())}
fn be_pos(cx:i32,cz:i32,x:i32,y:i32,z:i32)->Result<()>{if x.div_euclid(16)!=cx||z.div_euclid(16)!=cz||!(-64..=319).contains(&y){return invalid("block entity position/chunk mismatch");}Ok(())}
fn text(s:&str,cap:usize)->Result<()>{limit(s.len(),cap,"string")?;if s.is_empty()||s.chars().any(char::is_control){return invalid("invalid identifier/state text");}Ok(())}
fn nonempty(b:&[u8])->Result<()>{limit(b.len(),MAX_PAYLOAD,"blob")?;if b.is_empty(){return invalid("empty opaque blob");}Ok(())}
impl WalOp{
    fn requires_schema(&self)->bool{matches!(self,Self::SetBlockId{..}|Self::SetBlockIdBatch{..}|Self::CommitChunkDelta{..})}
    pub fn tag(&self)->u8{match self{Self::SetBlock{..}=>1,Self::SetBlockBatch{..}=>2,Self::ReplaceChunkRaw{..}=>3,Self::DeleteChunk{..}=>4,Self::SetBlockEntity{..}=>5,Self::RemoveBlockEntity{..}=>6,Self::UpsertDisplay{..}=>7,Self::RemoveDisplay{..}=>8,Self::Checkpoint{..}=>9,Self::SetBlockId{..}=>10,Self::SetBlockIdBatch{..}=>11,Self::CommitChunkDelta{..}=>12}}
    pub fn validate(&self,c:RegionCoord)->Result<()>{match self{
        Self::SetBlock{cx,cz,lx,y,lz,block_state}=>{chunk(c,*cx,*cz)?;local(*lx,*y,*lz)?;text(block_state,MAX_STATE_BYTES)},
        Self::SetBlockBatch{cx,cz,palette,edits}=>{chunk(c,*cx,*cz)?;limit(palette.len(),MAX_PALETTE,"palette")?;limit(edits.len(),MAX_BATCH,"batch")?;
            if palette.is_empty()||edits.is_empty(){return invalid("empty batch");}
            for s in palette{text(s,MAX_STATE_BYTES)?;}for &(x,y,z,i)in edits{local(x,y,z)?;if usize::from(i)>=palette.len(){return invalid("palette index");}}Ok(())},
        Self::SetBlockId{cx,cz,lx,y,lz,..}=>{chunk(c,*cx,*cz)?;local(*lx,*y,*lz)},
        Self::SetBlockIdBatch{cx,cz,palette,edits}=>{
            chunk(c,*cx,*cz)?;limit(palette.len(),MAX_PALETTE,"palette")?;limit(edits.len(),MAX_BATCH,"batch")?;
            if palette.is_empty()||edits.is_empty(){return invalid("empty batch");}
            for &(x,y,z,i) in edits{local(x,y,z)?;if usize::from(i)>=palette.len(){return invalid("palette index");}}Ok(())
        },
        Self::CommitChunkDelta{cx,cz,save_gen,block_palette,block_edits,be_changes,..}=>{
            chunk(c,*cx,*cz)?;
            if *save_gen==0{return invalid("zero chunk save generation");}
            validate_delta(block_palette,block_edits,be_changes)
        },
        Self::ReplaceChunkRaw{cx,cz,chunk_blob}=>{chunk(c,*cx,*cz)?;nonempty(chunk_blob)},
        Self::DeleteChunk{cx,cz}=>chunk(c,*cx,*cz),
        Self::SetBlockEntity{cx,cz,x,y,z,id,nbt_bytes}=>{chunk(c,*cx,*cz)?;be_pos(*cx,*cz,*x,*y,*z)?;text(id,256)?;nonempty(nbt_bytes)},
        Self::RemoveBlockEntity{cx,cz,x,y,z}=>{chunk(c,*cx,*cz)?;be_pos(*cx,*cz,*x,*y,*z)},
        Self::UpsertDisplay{entity_bytes,..}=>nonempty(entity_bytes),
        Self::RemoveDisplay{..}|Self::Checkpoint{..}=>Ok(()),
    }}
    /// Exact framed byte charge including the existing 17-byte record header/CRC.
    pub fn encoded_record_len(&self,region:RegionCoord)->WalResult<u64>{
        self.validate(region)?;Ok((REC_OVERHEAD+payload(self)?.len()) as u64)
    }
    /// Same conservative retained expansion charge used by writer admission.
    pub fn expanded_cost(&self)->u64{op_cost(self)}
}
fn validate_delta(palette:&[String],edits:&[WalBlockEdit],changes:&[WalBlockEntityChange])->Result<()>{
    limit(palette.len(),MAX_PALETTE,"delta palette")?;limit(edits.len(),MAX_BATCH,"delta edits")?;
    limit(changes.len(),MAX_BATCH,"delta BE changes")?;
    let mut names=BTreeSet::new();
    // cx/cz, save_gen, hash and three u32 counts. All steps stay under
    // MAX_PAYLOAD, so the subsequent encoding cannot allocate an oversized frame.
    let mut bytes=60usize;
    for name in palette{
        text(name,MAX_STATE_BYTES)?;
        if !names.insert(name){return invalid("duplicate delta palette state");}
        bytes=bytes.checked_add(4+name.len()).ok_or(WalError::Limit("delta payload"))?;
    }
    let mut seen=BTreeSet::new();
    for edit in edits{
        local(edit.x,edit.y,edit.z)?;
        if edit.palette_index as usize>=palette.len()||!seen.insert((edit.x,edit.y,edit.z)){
            return invalid("delta duplicate cell or palette index");
        }
    }
    bytes=bytes.checked_add(8*edits.len()).ok_or(WalError::Limit("delta payload"))?;
    seen.clear();
    for change in changes{
        local(change.x,change.y,change.z)?;
        if !seen.insert((change.x,change.y,change.z))||change.expected_gen==Some(0){
            return invalid("delta duplicate BE cell or zero expected generation");
        }
        let mut size=6+8*usize::from(change.expected_gen.is_some());
        if let Some(post)=&change.postimage{
            text(&post.kind,256)?;limit(post.payload_bytes.len(),MAX_PAYLOAD,"durable BE payload")?;
            if post.generation==0||post.payload_version==0{return invalid("zero durable BE generation/version");}
            size=size.checked_add(18+post.kind.len()+post.payload_bytes.len()).ok_or(WalError::Limit("delta BE payload"))?;
        }
        bytes=bytes.checked_add(size).ok_or(WalError::Limit("delta payload"))?;
        limit(bytes,MAX_PAYLOAD,"delta payload")?;
    }
    limit(bytes,MAX_PAYLOAD,"delta payload")
}
fn put(out:&mut Vec<u8>,bytes:&[u8])->Result<()>{if bytes.len()>MAX_PAYLOAD.saturating_sub(out.len()){return Err(WalError::Limit("payload"));}out.extend_from_slice(bytes);Ok(())}
macro_rules! num{($out:expr,$($v:expr),+)=>{{$(put($out,&($v).to_le_bytes())?;)+}}}
fn blob(out:&mut Vec<u8>,b:&[u8])->Result<()>{limit(b.len(),MAX_PAYLOAD,"blob")?;num!(out,b.len() as u32);put(out,b)}
fn payload(op:&WalOp)->Result<Vec<u8>>{
    let mut v=Vec::new();let o=&mut v;match op{
        WalOp::SetBlock{cx,cz,lx,y,lz,block_state}=>{num!(o,*cx,*cz,*lx,*y,*lz);blob(o,block_state.as_bytes())?;},
        WalOp::SetBlockBatch{cx,cz,palette,edits}=>{num!(o,*cx,*cz,palette.len() as u32);for s in palette{blob(o,s.as_bytes())?;}num!(o,edits.len() as u32);for &(x,y,z,i)in edits{num!(o,x,y,z,i);}},
        WalOp::SetBlockId{cx,cz,lx,y,lz,state_id}=>{num!(o,*cx,*cz,*lx,*y,*lz,*state_id);},
        WalOp::SetBlockIdBatch{cx,cz,palette,edits}=>{
            let n=u32::try_from(palette.len()).map_err(|_|WalError::Limit("palette"))?;
            num!(o,*cx,*cz,n);for id in palette{num!(o,*id);}
            let n=u32::try_from(edits.len()).map_err(|_|WalError::Limit("batch"))?;
            num!(o,n);for &(x,y,z,i) in edits{num!(o,x,y,z,i);}
        },
        WalOp::CommitChunkDelta{cx,cz,save_gen,content_hash,block_palette,block_edits,be_changes}=>{
            num!(o,*cx,*cz,*save_gen);put(o,content_hash)?;
            num!(o,block_palette.len() as u32);for state in block_palette{blob(o,state.as_bytes())?;}
            num!(o,block_edits.len() as u32);
            for edit in block_edits{num!(o,edit.x,edit.y,edit.z,edit.palette_index);}
            num!(o,be_changes.len() as u32);
            for change in be_changes{
                num!(o,change.x,change.y,change.z);
                match change.expected_gen{None=>num!(o,0u8),Some(generation)=>num!(o,1u8,generation)}
                match &change.postimage{
                    None=>num!(o,0u8),
                    Some(post)=>{num!(o,1u8,post.generation,post.payload_version);blob(o,post.kind.as_bytes())?;blob(o,&post.payload_bytes)?;}
                }
            }
        },
        WalOp::ReplaceChunkRaw{cx,cz,chunk_blob}=>{num!(o,*cx,*cz);blob(o,chunk_blob)?;},
        WalOp::DeleteChunk{cx,cz}=>{num!(o,*cx,*cz);},
        WalOp::SetBlockEntity{cx,cz,x,y,z,id,nbt_bytes}=>{num!(o,*cx,*cz,*x,*y,*z);blob(o,id.as_bytes())?;blob(o,nbt_bytes)?;},
        WalOp::RemoveBlockEntity{cx,cz,x,y,z}=>{num!(o,*cx,*cz,*x,*y,*z);},
        WalOp::UpsertDisplay{id,entity_bytes}=>{put(o,id)?;blob(o,entity_bytes)?;},
        WalOp::RemoveDisplay{id}=>put(o,id)?,
        WalOp::Checkpoint{compacted_through_seq}=>{num!(o,*compacted_through_seq);},
    }Ok(v)
}
struct Reader<'a>{left:&'a[u8]}
impl<'a> Reader<'a>{
    fn take(&mut self,n:usize)->Result<&'a[u8]>{let Some((a,b))=self.left.split_at_checked(n)else{return corrupt("truncated payload");};self.left=b;Ok(a)}
    fn fixed<const N:usize>(&mut self)->Result<[u8;N]>{let mut a=[0;N];a.copy_from_slice(self.take(N)?);Ok(a)}
    fn u8(&mut self)->Result<u8>{Ok(self.fixed::<1>()?[0])}
    fn i16(&mut self)->Result<i16>{Ok(i16::from_le_bytes(self.fixed()?))}
    fn u16(&mut self)->Result<u16>{Ok(u16::from_le_bytes(self.fixed()?))}
    fn i32(&mut self)->Result<i32>{Ok(i32::from_le_bytes(self.fixed()?))}
    fn u32(&mut self)->Result<u32>{Ok(u32::from_le_bytes(self.fixed()?))}
    fn u64(&mut self)->Result<u64>{Ok(u64::from_le_bytes(self.fixed()?))}
    fn count(&mut self,cap:usize)->Result<usize>{let n=self.u32()? as usize;limit(n,cap,"declared count")?;Ok(n)}
    fn bytes(&mut self,cap:usize)->Result<Vec<u8>>{let n=self.count(cap)?;Ok(self.take(n)?.to_vec())}
    fn string(&mut self,cap:usize)->Result<String>{let n=self.count(cap)?;let s=std::str::from_utf8(self.take(n)?).map_err(|_|WalError::Corrupt("invalid UTF-8"))?;text(s,cap)?;Ok(s.into())}
}
fn parse_payload(tag:u8,b:&[u8],c:RegionCoord)->Result<WalOp>{
    let r=&mut Reader{left:b};let op=match tag{
        1=>WalOp::SetBlock{cx:r.i32()?,cz:r.i32()?,lx:r.u8()?,y:r.i16()?,lz:r.u8()?,block_state:r.string(MAX_STATE_BYTES)?},
        2=>{let cx=r.i32()?;let cz=r.i32()?;let n=r.count(MAX_PALETTE)?;
            if n>r.left.len()/4{return corrupt("palette length exceeds frame");}let mut palette=Vec::with_capacity(n);for _ in 0..n{palette.push(r.string(MAX_STATE_BYTES)?);}
            let n=r.count(MAX_BATCH)?;if n>r.left.len()/6{return corrupt("edit length exceeds frame");}let mut edits=Vec::with_capacity(n);
            for _ in 0..n{edits.push((r.u8()?,r.i16()?,r.u8()?,r.u16()?));}WalOp::SetBlockBatch{cx,cz,palette,edits}},
        3=>WalOp::ReplaceChunkRaw{cx:r.i32()?,cz:r.i32()?,chunk_blob:r.bytes(MAX_PAYLOAD)?},
        4=>WalOp::DeleteChunk{cx:r.i32()?,cz:r.i32()?},
        5=>WalOp::SetBlockEntity{cx:r.i32()?,cz:r.i32()?,x:r.i32()?,y:r.i32()?,z:r.i32()?,id:r.string(256)?,nbt_bytes:r.bytes(MAX_PAYLOAD)?},
        6=>WalOp::RemoveBlockEntity{cx:r.i32()?,cz:r.i32()?,x:r.i32()?,y:r.i32()?,z:r.i32()?},
        7=>WalOp::UpsertDisplay{id:r.fixed()?,entity_bytes:r.bytes(MAX_PAYLOAD)?},
        8=>WalOp::RemoveDisplay{id:r.fixed()?},9=>WalOp::Checkpoint{compacted_through_seq:r.u64()?},
        10=>WalOp::SetBlockId{cx:r.i32()?,cz:r.i32()?,lx:r.u8()?,y:r.i16()?,lz:r.u8()?,state_id:r.u32()?},
        11=>{
            let cx=r.i32()?;let cz=r.i32()?;let n=r.count(MAX_PALETTE)?;
            if n==0{return corrupt("empty palette");}
            if n>r.left.len()/4{return corrupt("palette length exceeds frame");}
            let mut palette=Vec::with_capacity(n);for _ in 0..n{palette.push(r.u32()?);}
            let n=r.count(MAX_BATCH)?;
            if n==0{return corrupt("empty batch");}
            if n>r.left.len()/6{return corrupt("edit length exceeds frame");}
            let mut edits=Vec::with_capacity(n);
            for _ in 0..n{edits.push((r.u8()?,r.i16()?,r.u8()?,r.u16()?));}
            WalOp::SetBlockIdBatch{cx,cz,palette,edits}
        },
        12=>{
            let cx=r.i32()?;let cz=r.i32()?;let save_gen=r.u64()?;let content_hash=r.fixed()?;
            let n=r.count(MAX_PALETTE)?;
            if n>r.left.len()/5{return corrupt("delta palette length exceeds frame");}
            let mut block_palette=Vec::with_capacity(n);for _ in 0..n{block_palette.push(r.string(MAX_STATE_BYTES)?);}
            let n=r.count(MAX_BATCH)?;
            if n>r.left.len()/8{return corrupt("delta edit length exceeds frame");}
            let mut block_edits=Vec::with_capacity(n);for _ in 0..n{
                block_edits.push(WalBlockEdit{x:r.u8()?,y:r.i16()?,z:r.u8()?,palette_index:r.u32()?});
            }
            let n=r.count(MAX_BATCH)?;
            if n>r.left.len()/6{return corrupt("delta BE length exceeds frame");}
            let mut be_changes=Vec::with_capacity(n);for _ in 0..n{
                let x=r.u8()?;let y=r.i16()?;let z=r.u8()?;
                let expected_gen=match r.u8()?{0=>None,1=>Some(r.u64()?),_=>return corrupt("delta expected BE generation option")};
                let postimage=match r.u8()?{
                    0=>None,1=>Some(WalBlockEntityRecord{generation:r.u64()?,payload_version:r.u16()?,
                        kind:r.string(256)?,payload_bytes:r.bytes(MAX_PAYLOAD)?}),
                    _=>return corrupt("delta BE postimage option"),
                };
                be_changes.push(WalBlockEntityChange{x,y,z,expected_gen,postimage});
            }
            WalOp::CommitChunkDelta{cx,cz,save_gen,content_hash,block_palette,block_edits,be_changes}
        },
        _=>return corrupt("unknown WAL tag"),
    };if !r.left.is_empty(){return corrupt("trailing op bytes");}op.validate(c)?;Ok(op)
}
fn header(c:RegionCoord)->Vec<u8>{let mut v=b"ARWWAL01".to_vec();v.extend(1u16.to_le_bytes());v.extend(0u16.to_le_bytes());v.extend(c.rx.to_le_bytes());v.extend(c.rz.to_le_bytes());v}
fn wal_header_len(schema:Option<WalSchemaBinding>)->usize{
    if schema.is_some(){WAL_HEADER_V2_LEN}else{WAL_HEADER_LEN}
}
fn bound_header(c:RegionCoord,schema:Option<WalSchemaBinding>)->Vec<u8>{
    match schema {
        None=>header(c),
        Some(schema)=>{
            let mut v=Vec::with_capacity(WAL_HEADER_V2_LEN);
            v.extend(b"ARWWAL02");v.extend(2u16.to_le_bytes());v.extend(0u16.to_le_bytes());
            v.extend(c.rx.to_le_bytes());v.extend(c.rz.to_le_bytes());
            v.extend(schema.data_version.to_le_bytes());v.extend(schema.palette_hash);
            v
        }
    }
}
fn read_wal_schema(wal:&mut File,c:RegionCoord)->Result<Option<WalSchemaBinding>>{
    let prefix=read_exact_at(wal,0,WAL_HEADER_LEN)?;
    if prefix==header(c){return Ok(None);}
    let mut r=Reader{left:&prefix};
    if r.take(8)?!=b"ARWWAL02"||r.u16()?!=2||r.u16()?!=0||r.i32()?!=c.rx||r.i32()?!=c.rz{
        return corrupt("WAL header magic/version/flags/region");
    }
    let suffix=read_exact_at(wal,WAL_HEADER_LEN as u64,WAL_HEADER_V2_LEN-WAL_HEADER_LEN)?;
    let mut r=Reader{left:&suffix};
    Ok(Some(WalSchemaBinding{data_version:r.u32()?,palette_hash:r.fixed()?}))
}
fn ack_header(c:RegionCoord,g:u64)->Vec<u8>{let mut v=b"ARWACK01".to_vec();v.extend(g.to_le_bytes());v.extend(c.rx.to_le_bytes());v.extend(c.rz.to_le_bytes());v}
#[derive(Debug,Clone,PartialEq,Eq)]pub struct WalRecord{pub seq:u64,pub op:WalOp}
fn encode_record(c:RegionCoord,rec:&WalRecord)->Result<Vec<u8>>{
    rec.op.validate(c)?;if rec.seq==0{return invalid("zero seq");}let p=payload(&rec.op)?;
    let mut v=Vec::with_capacity(REC_OVERHEAD+p.len());v.extend(rec.seq.to_le_bytes());v.push(rec.op.tag());v.extend((p.len() as u32).to_le_bytes());v.extend(p);
    let crc=crc32(&v);v.extend(crc.to_le_bytes());Ok(v)
}
fn decode_record(c:RegionCoord,b:&[u8])->Result<WalRecord>{
    if b.len()<REC_OVERHEAD{return corrupt("short record");}let mut r=Reader{left:b};let seq=r.u64()?;let tag=r.u8()?;let n=r.count(MAX_PAYLOAD)?;
    let p=r.take(n)?;let expected=r.u32()?;if !r.left.is_empty()||seq==0||crc32(&b[..b.len()-4])!=expected{return corrupt("record CRC/size/sequence");}
    Ok(WalRecord{seq,op:parse_payload(tag,p,c)?})
}
fn receipt(seq:u64,end:u64,b:&[u8])->Vec<u8>{let mut v=Vec::with_capacity(ACK_LEN);v.extend(seq.to_le_bytes());v.extend(end.to_le_bytes());v.extend(sha(b));let crc=crc32(&v);v.extend(crc.to_le_bytes());v}
fn read_exact_at(f:&mut File,off:u64,n:usize)->Result<Vec<u8>>{f.seek(SeekFrom::Start(off))?;let mut b=vec![0;n];f.read_exact(&mut b)?;Ok(b)}

pub type LocalBlockEdits=BTreeMap<(u8,i16,u8),String>;
pub type LocalBlockIdEdits=BTreeMap<(u8,i16,u8),u32>;
pub type BlockEntityEdit=Option<(String,Vec<u8>)>;
pub type DurableBlockEntityEdits=BTreeMap<(u8,i16,u8),Option<WalBlockEntityRecord>>;

#[derive(Debug,Clone,Default,PartialEq,Eq)]
pub struct RegionWalOverlay{
    pub block_edits:BTreeMap<(i32,i32),LocalBlockEdits>,
    /// Latest integer block edits; never reinterpret an ID as a text state.
    /// Ordered records remain the authoritative replay journal.
    pub block_id_edits:BTreeMap<(i32,i32),LocalBlockIdEdits>,
    pub replaced_chunks:BTreeMap<(i32,i32),Vec<u8>>,pub deleted_chunks:BTreeSet<(i32,i32)>,
    pub block_entity_edits:BTreeMap<(i32,i32,i32),BlockEntityEdit>,
    /// Latest tag-12 metadata and explicit BE postimages/tombstones. High
    /// water is WAL-only until combined with the immutable base metadata.
    pub chunk_durability:BTreeMap<(i32,i32),ChunkDurabilityMeta>,
    pub durable_block_entity_edits:BTreeMap<(i32,i32),DurableBlockEntityEdits>,
    pub display_edits:BTreeMap<[u8;16],Option<Vec<u8>>>,
    /// Counts ordered post-checkpoint operations, not distinct positions.
    pub pending_edit_count:usize,pub last_seq:u64,pub compacted_through_seq:u64,
    /// Authoritative ordered replay. Collapsed maps are acceleration views,
    /// not permission to reorder block/BE/display operations. Native raw
    /// chunk replacement covers block/biome/BE; display stream independent.
    /// If native semantics include implicit removal, execute exact ordered
    /// effects; encode explicit display moves/removals and validate ownership.
    pub ordered_records:Vec<WalRecord>,
    expanded_cost:u64,
    schema:Option<WalSchemaBinding>,
}
// Serialized byte caps alone miss palette expansion (one 4KiB state
// repeated 98k times). Charge ordered payload + collapsed view allocations
// conservatively per edit, including duplicate writes; force compaction
// before this cap. This is not a claim of allocator-exact RSS.
fn op_cost(op:&WalOp)->u64{
    let add=|n:usize|n as u64;match op{
        WalOp::SetBlock{block_state,..}=>256+2*add(block_state.len()),
        WalOp::SetBlockBatch{palette,edits,..}=>{
            let mut n=256u64;for s in palette{n=n.saturating_add(64+add(s.len()));}
            for &(_,_,_,id)in edits{let size=palette.get(usize::from(id)).map_or(u64::MAX,|s|add(s.len()));n=n.saturating_add(160).saturating_add(size);}n
        }
        WalOp::SetBlockId{..}=>256,
        WalOp::SetBlockIdBatch{palette,edits,..}=>256u64.saturating_add(4*add(palette.len())).saturating_add(164*add(edits.len())),
        WalOp::CommitChunkDelta{block_palette,block_edits,be_changes,..}=>{
            let mut n=384u64;
            for state in block_palette{n=n.saturating_add(64+add(state.len()));}
            for edit in block_edits{
                let size=block_palette.get(edit.palette_index as usize).map_or(u64::MAX,|s|add(s.len()));
                n=n.saturating_add(192).saturating_add(size);
            }
            for change in be_changes{
                n=n.saturating_add(256);
                if let Some(post)=&change.postimage{
                    n=n.saturating_add(2*(add(post.kind.len())+add(post.payload_bytes.len())));
                }
            }
            n
        },
        WalOp::ReplaceChunkRaw{chunk_blob,..}=>256+2*add(chunk_blob.len()),
        WalOp::SetBlockEntity{id,nbt_bytes,..}=>256+2*(add(id.len())+add(nbt_bytes.len())),
        WalOp::UpsertDisplay{entity_bytes,..}=>256+2*add(entity_bytes.len()),_=>256,
    }
}
impl RegionWalOverlay{
    pub fn expanded_cost(&self)->u64{self.expanded_cost}
    fn at(through:u64,schema:Option<WalSchemaBinding>)->Self{Self{last_seq:through,compacted_through_seq:through,schema,..Default::default()}}
    fn precheck(&self,op:&WalOp)->Result<()>{
        let edited=match op{WalOp::SetBlock{cx,cz,..}|WalOp::SetBlockBatch{cx,cz,..}|WalOp::SetBlockId{cx,cz,..}|WalOp::SetBlockIdBatch{cx,cz,..}|WalOp::CommitChunkDelta{cx,cz,..}|WalOp::SetBlockEntity{cx,cz,..}|WalOp::RemoveBlockEntity{cx,cz,..}=>Some((*cx,*cz)),_=>None};
        if edited.is_some_and(|k|self.deleted_chunks.contains(&k)){return invalid("edit deleted chunk without replacement");}
        if matches!(op,WalOp::Checkpoint{..}){return invalid("checkpoint reserved for compactor");}
        if let WalOp::CommitChunkDelta{cx,cz,save_gen,..}=op
            && self.chunk_durability.get(&(*cx,*cz)).is_some_and(|meta|meta.save_gen>=*save_gen){
            return invalid("nonincreasing chunk save generation");
        }
        if self.expanded_cost.saturating_add(op_cost(op))>MAX_OVERLAY_EXPANDED{return Err(WalError::Limit("overlay expansion; compact/backpressure"));}Ok(())
    }
    fn clear_chunk_views(&mut self,cx:i32,cz:i32){
        self.block_edits.remove(&(cx,cz));self.block_id_edits.remove(&(cx,cz));
        self.block_entity_edits.retain(|&(x,_,z),_|x.div_euclid(16)!=cx||z.div_euclid(16)!=cz);
        self.chunk_durability.remove(&(cx,cz));self.durable_block_entity_edits.remove(&(cx,cz));
    }
    fn apply_block_text(&mut self,chunk:(i32,i32),pos:(u8,i16,u8),state:&str){
        if let Some(ids)=self.block_id_edits.get_mut(&chunk){ids.remove(&pos);}
        self.block_edits.entry(chunk).or_default().insert(pos,state.to_owned());
    }
    fn apply_block_id(&mut self,chunk:(i32,i32),pos:(u8,i16,u8),state_id:u32){
        if let Some(states)=self.block_edits.get_mut(&chunk){states.remove(&pos);}
        self.block_id_edits.entry(chunk).or_default().insert(pos,state_id);
    }
    fn apply(&mut self,r:WalRecord){match &r.op{
        WalOp::SetBlock{cx,cz,lx,y,lz,block_state}=>self.apply_block_text((*cx,*cz),(*lx,*y,*lz),block_state),
        WalOp::SetBlockBatch{cx,cz,palette,edits}=>{
            for &(x,y,z,i) in edits{self.apply_block_text((*cx,*cz),(x,y,z),&palette[usize::from(i)]);}
        },
        WalOp::SetBlockId{cx,cz,lx,y,lz,state_id}=>self.apply_block_id((*cx,*cz),(*lx,*y,*lz),*state_id),
        WalOp::SetBlockIdBatch{cx,cz,palette,edits}=>{
            for &(x,y,z,i) in edits{self.apply_block_id((*cx,*cz),(x,y,z),palette[usize::from(i)]);}
        },
        WalOp::CommitChunkDelta{cx,cz,save_gen,content_hash,block_palette,block_edits,be_changes}=>{
            let coord=(*cx,*cz);
            for edit in block_edits{
                self.apply_block_text(coord,(edit.x,edit.y,edit.z),&block_palette[edit.palette_index as usize]);
            }
            let mut high=self.chunk_durability.get(&coord).map_or(0,|meta|meta.be_gen_high_water);
            for change in be_changes{
                high=high.max(change.expected_gen.unwrap_or(0));
                if let Some(post)=&change.postimage{high=high.max(post.generation);}
                self.durable_block_entity_edits.entry(coord).or_default()
                    .insert((change.x,change.y,change.z),change.postimage.clone());
            }
            self.chunk_durability.insert(coord,ChunkDurabilityMeta{
                save_gen:*save_gen,last_input_sha256:*content_hash,be_gen_high_water:high,
            });
        },
        WalOp::ReplaceChunkRaw{cx,cz,chunk_blob}=>{self.clear_chunk_views(*cx,*cz);self.deleted_chunks.remove(&(*cx,*cz));self.replaced_chunks.insert((*cx,*cz),chunk_blob.clone());},
        WalOp::DeleteChunk{cx,cz}=>{self.clear_chunk_views(*cx,*cz);self.replaced_chunks.remove(&(*cx,*cz));self.deleted_chunks.insert((*cx,*cz));},
        WalOp::SetBlockEntity{x,y,z,id,nbt_bytes,..}=>{self.block_entity_edits.insert((*x,*y,*z),Some((id.clone(),nbt_bytes.clone())));},
        WalOp::RemoveBlockEntity{x,y,z,..}=>{self.block_entity_edits.insert((*x,*y,*z),None);},
        WalOp::UpsertDisplay{id,entity_bytes}=>{self.display_edits.insert(*id,Some(entity_bytes.clone()));},
        WalOp::RemoveDisplay{id}=>{self.display_edits.insert(*id,None);},
        WalOp::Checkpoint{..}=>return, // never called for checkpoints
    }self.expanded_cost=self.expanded_cost.saturating_add(op_cost(&r.op));self.last_seq=r.seq;self.ordered_records.push(r);self.pending_edit_count=self.ordered_records.len();}
}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct WalReplayReport{/// Includes rotated leading checkpoint, if present.
    pub valid_records:usize,pub last_seq:u64,pub compacted_through_seq:u64,pub truncated_tail_bytes:usize,pub corrupt_tail_detected:bool}
#[derive(Debug,Clone)]
pub struct CompactionPlan{pub generation:u64,pub snapshot_through_seq:u64,pub base_sha256:Hash,pub overlay:Arc<RegionWalOverlay>}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct CompactionResult{pub generation:u64,pub compacted_through_seq:u64,pub last_seq:u64,pub retained_records:usize,pub active_base_path:PathBuf,pub active_wal_path:PathBuf}
/// This adapter is mandatory, not default allow. Validate actual ARW
/// region/registry/full chunk and BE NBT, display ownership (opaque bytes/UUID
/// alone cannot prove region), existing chunk semantics and ordered state.
/// validate_compaction must independently verify new archive is the old base
/// plus EXACT plan.overlay.ordered_records through S, including all opaque data;
/// hashing supplied bytes alone cannot establish semantic equivalence.
/// No side effects or external network access in validation.
pub trait WalValidation:Send+Sync{
    /// The schema binding is supplied by the owner. The default proves
    /// membership in the current generated registry, not the hash's lineage.
    fn validate_block_state_id(&self,_schema:WalSchemaBinding,state_id:u32)->WalResult<()>{
        if crate::block_props::try_block_meta(state_id).is_some(){Ok(())}else{invalid("unregistered block state id")}
    }
    fn validate_base_bytes(&self,coord:RegionCoord,bytes:&[u8])->Result<()>;
    fn validate_base_file(&self,coord:RegionCoord,path:&Path)->Result<()>;
    fn validate_op(&self,coord:RegionCoord,base:&Path,overlay:&RegionWalOverlay,op:&WalOp)->Result<()>;
    fn validate_compaction(&self,coord:RegionCoord,old_base:&Path,plan:&CompactionPlan,new_bytes:&[u8])->Result<()>;
}

// Concrete restricted archive validator. The WAL framing itself predates a
// documented raw replacement/display payload schema; those two operations
// are admitted only with the explicit existing ARW/DisplayScene profile.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum BlockEntityNbtEncoding{NamedFull,NetworkPayload}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum ArchiveMutationProfile{BlockAndExistingEntityEdits,ArwChunkAndDisplayScene}
pub struct ArchiveWalValidator{
    compressor:Arc<dyn super::container::StreamCompressor>,
    source_fingerprint:Hash,biomes:BTreeSet<String>,nbt:BlockEntityNbtEncoding,profile:ArchiveMutationProfile,
}
impl ArchiveWalValidator{
    /// The caller supplies the actual pinned biome registry and world archive
    /// origin. Unknown registry fallback is never accepted for a writable WAL.
    pub fn new(compressor:Arc<dyn super::container::StreamCompressor>,source_fingerprint:Hash,
        biomes:BTreeSet<String>,nbt:BlockEntityNbtEncoding,profile:ArchiveMutationProfile)->Result<Self>{
        if !arrow_protocol::generated::FROM_OFFICIAL_REPORTS||source_fingerprint==[0;32]
            ||biomes.is_empty()||biomes.len()>65536||biomes.iter().any(|s|s.is_empty()||s.len()>MAX_STATE_BYTES){
            return invalid("official block registry, actual biome registry and source fingerprint required");
        }
        Ok(Self{compressor,source_fingerprint,biomes,nbt,profile})
    }
    fn read_file(&self,path:&Path)->Result<Vec<u8>>{
        let n=regular(path)?;if n==0||n>MAX_BASE_BYTES{return Err(WalError::Limit("archive file bytes"));}
        let n=usize::try_from(n).map_err(|_|WalError::Limit("archive host bytes"))?;
        let mut bytes=Vec::new();bytes.try_reserve_exact(n).map_err(|_|WalError::Limit("archive allocation"))?;
        let mut f=File::open(path)?.take(n as u64+1);f.read_to_end(&mut bytes)?;
        if bytes.len()!=n||regular(path)?!=n as u64{return corrupt("archive file changed");}Ok(bytes)
    }
    fn decode(&self,region:RegionCoord,bytes:&[u8])->Result<super::container::ArwArchiveInput>{
        use super::container::{ArwReader,ArwFlags};
        let reader=ArwReader::new(bytes,self.compressor.as_ref()).map_err(|_|WalError::Corrupt("ARW physical archive"))?;
        let header=reader.header();
        if header.data_version!=5023||header.section_min_y!=-4||header.section_count!=24
            ||header.flags&ArwFlags::SHARDED_REGION==0||header.flags&ArwFlags::HAS_SOURCE_FINGERPRINT==0
            ||header.source_fingerprint!=self.source_fingerprint{return invalid("ARW region registry/profile/lineage");}
        let data=reader.read_full_archive().map_err(|_|WalError::Corrupt("ARW normalized streams"))?
            .into_input().map_err(|_|WalError::Corrupt("ARW remap"))?;
        self.validate_input(region,&data)?;Ok(data)
    }
    fn validate_input(&self,region:RegionCoord,a:&super::container::ArwArchiveInput)->Result<()>{
        let mut coords=BTreeSet::new();
        for c in &a.chunks{
            chunk(region,c.cx,c.cz)?;
            if !coords.insert((c.cx,c.cz))||c.block_sections.len()!=24||c.biome_sections.len()!=24
                ||c.block_palette.is_empty()||c.biome_palette.is_empty(){return invalid("ARW chunk shape/coordinate");}
            for s in &c.block_palette{exact_state(s)?;}
            if c.biome_palette.iter().any(|s|!self.biomes.contains(s)){return invalid("unregistered archive biome");}
            let mut entities=BTreeSet::new();
            for e in &c.block_entities{
                be_pos(c.cx,c.cz,e.x,e.y,e.z)?;
                if !entities.insert((e.x,e.y,e.z)){return invalid("duplicate block entity coordinate");}
                self.validate_nbt(e)?;
            }
        }
        let roots=scene_roots(a.display_scene_bytes.as_deref())?;
        validate_display_roots(region,&roots)?;
        Ok(())
    }
    fn validate_nbt(&self,e:&super::container::InternedBlockEntity)->Result<()>{decode_archive_block_entity(e,self.nbt).map(|_|())}
    fn replay(&self,region:RegionCoord,base:&Path,overlay:&RegionWalOverlay)->Result<super::container::ArwArchiveInput>{
        let bytes=self.read_file(base)?;let mut a=self.decode(region,&bytes)?;
        let mut last=overlay.compacted_through_seq;
        for rec in &overlay.ordered_records{
            if last.checked_add(1)!=Some(rec.seq){return corrupt("ordered replay sequence");}
            self.apply(region,&mut a,&rec.op)?;last=rec.seq;
        }
        if last!=overlay.last_seq{return corrupt("ordered replay head");}Ok(a)
    }
    fn apply(&self,region:RegionCoord,a:&mut super::container::ArwArchiveInput,op:&WalOp)->Result<()>{
        use super::container::{ArwFlags,InternedBlockEntity};
        op.validate(region)?;
        match op{
            WalOp::SetBlock{cx,cz,lx,y,lz,block_state}=>{
                let c=find_chunk(a,*cx,*cz)?;set_archive_block(c,*lx,*y,*lz,block_state)?;
            },
            WalOp::SetBlockBatch{cx,cz,palette,edits}=>{
                for s in palette{exact_state(s)?;}
                let c=find_chunk(a,*cx,*cz)?;let mut cells=BTreeSet::new();
                for &(lx,y,lz,i) in edits{
                    if !cells.insert((lx,y,lz)){return invalid("duplicate batch cell");}
                    set_archive_block(c,lx,y,lz,palette.get(usize::from(i)).ok_or(WalError::Invalid("batch palette"))?)?;
                }
            },
            WalOp::DeleteChunk{cx,cz}=>{
                let index=a.chunks.iter().position(|c|c.cx==*cx&&c.cz==*cz).ok_or(WalError::Invalid("delete absent chunk"))?;
                a.chunks.remove(index); // Display scene is independently owned.
            },
            WalOp::ReplaceChunkRaw{cx,cz,chunk_blob}=>{
                if self.profile!=ArchiveMutationProfile::ArwChunkAndDisplayScene{return invalid("raw chunk blob encoding not bound by owner");}
                let mut replacement=self.decode(region,chunk_blob)?;
                if replacement.chunks.len()!=1||replacement.chunks[0].cx!=*cx||replacement.chunks[0].cz!=*cz
                    ||replacement.display_scene_bytes.is_some(){return invalid("replacement requires exact one-chunk ARW archive without independent scene");}
                let new=replacement.chunks.pop().ok_or(WalError::Invalid("missing replacement chunk"))?;
                if let Some(i)=a.chunks.iter().position(|c|c.cx==*cx&&c.cz==*cz){a.chunks[i]=new;}else{a.chunks.push(new);}
            },
            WalOp::SetBlockEntity{cx,cz,x,y,z,id,nbt_bytes}=>{
                let c=find_chunk(a,*cx,*cz)?;
                let prior=c.block_entities.iter_mut().find(|e|(e.x,e.y,e.z)==(*x,*y,*z))
                    .ok_or(WalError::Invalid("new BE needs native block/type compatibility contract"))?;
                if prior.id!=*id{return invalid("BE type change requires native block/type compatibility");}
                let next=InternedBlockEntity{x:*x,y:*y,z:*z,id:id.clone(),nbt_payload:nbt_bytes.clone()};
                self.validate_nbt(&next)?;*prior=next;
            },
            WalOp::RemoveBlockEntity{cx,cz,x,y,z}=>{
                let c=find_chunk(a,*cx,*cz)?;
                let i=c.block_entities.iter().position(|e|(e.x,e.y,e.z)==(*x,*y,*z)).ok_or(WalError::Invalid("remove absent BE"))?;
                c.block_entities.remove(i);
            },
            WalOp::UpsertDisplay{id,entity_bytes}=>{
                if self.profile!=ArchiveMutationProfile::ArwChunkAndDisplayScene{return invalid("display payload encoding not bound by owner");}
                let mut incoming=scene_roots(Some(entity_bytes))?;
                if incoming.len()!=1||incoming[0].uuid!=Some(*id){return invalid("display upsert requires one exact scene root");}
                let next=incoming.pop().ok_or(WalError::Invalid("missing display root"))?;
                let mut roots=scene_roots(a.display_scene_bytes.as_deref())?;
                if let Some(i)=roots.iter().position(|e|e.uuid==Some(*id)){roots[i]=next;}else{roots.push(next);}
                validate_display_roots(region,&roots)?;
                a.display_scene_bytes=encode_scene_roots(roots)?;
            },
            WalOp::RemoveDisplay{id}=>{
                let mut roots=scene_roots(a.display_scene_bytes.as_deref())?;
                let i=roots.iter().position(|e|e.uuid==Some(*id)).ok_or(WalError::Invalid("missing display root"))?;
                roots.remove(i);validate_display_roots(region,&roots)?;a.display_scene_bytes=encode_scene_roots(roots)?;
            },
            WalOp::SetBlockId{cx,cz,lx,y,lz,state_id}=>{
                let state=canonical_state_id(*state_id)?;
                set_archive_block(find_chunk(a,*cx,*cz)?,*lx,*y,*lz,&state)?;
            },
            WalOp::SetBlockIdBatch{cx,cz,palette,edits}=>{
                let palette=palette.iter().map(|&id|canonical_state_id(id)).collect::<Result<Vec<_>>>()?;
                let c=find_chunk(a,*cx,*cz)?;let mut cells=BTreeSet::new();
                for &(lx,y,lz,i) in edits{
                    if !cells.insert((lx,y,lz)){return invalid("duplicate batch cell");}
                    set_archive_block(c,lx,y,lz,palette.get(usize::from(i)).ok_or(WalError::Invalid("batch palette"))?)?;
                }
            },
            WalOp::CommitChunkDelta{..}=>return invalid("durable chunk delta requires ARWWLD02 semantic owner"),
            WalOp::Checkpoint{..}=>return invalid("checkpoint is not an archive mutation"),
        }
        // No stale light/wire cache may survive any mutation; a native baker
        // will recompute dependencies from actual postimages after replay.
        a.flags&=!(ArwFlags::HAS_LIGHT|ArwFlags::HAS_WIRE_CACHE);
        for c in &mut a.chunks{c.light_payload=None;c.wire_payload=None;}
        if a.display_scene_bytes.is_some(){a.flags|=ArwFlags::HAS_DISPLAY_SCENE;}else{a.flags&=!ArwFlags::HAS_DISPLAY_SCENE;}
        Ok(())
    }
    /// Produce a real compacted candidate from the retained immutable base
    /// and exact ordered plan. RegionWalWriter independently replays it
    /// again before the fsynced manifest cutover.
    pub fn build_compaction(&self,region:RegionCoord,base:&Path,plan:&CompactionPlan)->Result<Vec<u8>>{
        if plan.snapshot_through_seq!=plan.overlay.last_seq{return invalid("compaction plan cut");}
        let bytes=self.read_file(base)?;
        if sha(&bytes)!=plan.base_sha256{return corrupt("compaction pinned base SHA");}
        let mut a=self.decode(region,&bytes)?;let mut last=plan.overlay.compacted_through_seq;
        for rec in &plan.overlay.ordered_records{
            if last.checked_add(1)!=Some(rec.seq){return corrupt("compaction ordered replay sequence");}
            self.apply(region,&mut a,&rec.op)?;last=rec.seq;
        }
        if last!=plan.snapshot_through_seq{return corrupt("compaction replay head");}
        super::container::build_archive(&a,self.compressor.as_ref()).map(|(v,_)|v).map_err(|_|WalError::Invalid("ARW compacted build"))
    }
}
impl WalValidation for ArchiveWalValidator{
    fn validate_base_bytes(&self,region:RegionCoord,bytes:&[u8])->Result<()>{self.decode(region,bytes).map(|_|())}
    fn validate_base_file(&self,region:RegionCoord,path:&Path)->Result<()>{self.validate_base_bytes(region,&self.read_file(path)?)}
    fn validate_op(&self,region:RegionCoord,base:&Path,overlay:&RegionWalOverlay,op:&WalOp)->Result<()>{
        // Conservative real replay; later owner may cache immutable decoded
        // bases/cut postimages. No unbound callback or accepting default.
        let mut a=self.replay(region,base,overlay)?;self.apply(region,&mut a,op)
    }
    fn validate_compaction(&self,region:RegionCoord,old_base:&Path,plan:&CompactionPlan,new_bytes:&[u8])->Result<()>{
        if plan.snapshot_through_seq!=plan.overlay.last_seq{return invalid("compaction plan cut");}
        let old=self.read_file(old_base)?;
        if sha(&old)!=plan.base_sha256{return corrupt("compaction base digest");}
        let mut expected=self.decode(region,&old)?;let mut last=plan.overlay.compacted_through_seq;
        for rec in &plan.overlay.ordered_records{
            if last.checked_add(1)!=Some(rec.seq){return corrupt("compaction ordered replay");}
            self.apply(region,&mut expected,&rec.op)?;last=rec.seq;
        }
        if last!=plan.snapshot_through_seq{return corrupt("compaction replay head");}
        let actual=self.decode(region,new_bytes)?;
        if !same_archive(&expected,&actual)?{return corrupt("compaction semantic postimage mismatch");}Ok(())
    }
}

pub(crate) fn decode_archive_block_entity(e:&super::container::InternedBlockEntity,encoding:BlockEntityNbtEncoding)->Result<arrow_protocol::NbtCompound>{
        use arrow_protocol::{NbtTag,PacketReader,generated::registries::block_entity_type};
        if block_entity_type::by_name(&e.id).is_none(){return invalid("unregistered block entity");}
        nonempty(&e.nbt_payload)?;
        let mut r=PacketReader::new(&e.nbt_payload);
        let tag=match encoding{
            BlockEntityNbtEncoding::NamedFull=>NbtTag::decode_named(&mut r).map(|(_,v)|v),
            BlockEntityNbtEncoding::NetworkPayload=>NbtTag::decode_network(&mut r),
        }.map_err(|_|WalError::Invalid("malformed block entity NBT"))?;
        let NbtTag::Compound(c)=&tag else{return invalid("block entity NBT root");};
        if r.remaining()!=0{return invalid("trailing block entity bytes");}
        let mut pending=vec![&tag];let mut nodes=0usize;
        while let Some(node)=pending.pop(){
            nodes=nodes.checked_add(1).ok_or(WalError::Limit("NBT node count"))?;
            if nodes>262144{return Err(WalError::Limit("NBT node count"));}
            match node{
                NbtTag::Compound(c)=>{let mut keys=BTreeSet::new();for(k,v)in c.entries(){
                    if !keys.insert(k){return invalid("duplicate NBT compound key");}pending.push(v);
                }},
                NbtTag::List(items)=>pending.extend(items.iter()),
                _=>{}
            }
            if pending.len()>262144{return Err(WalError::Limit("NBT pending nodes"));}
        }
        let require=matches!(encoding,BlockEntityNbtEncoding::NamedFull);
        if (require||c.get("id").is_some())&&c.get_str("id")!=Some(e.id.as_str()){return invalid("block entity NBT type mismatch");}
        for (key,value) in [("x",e.x),("y",e.y),("z",e.z)]{
            if (require||c.get(key).is_some())&&c.get_int(key)!=Some(value){return invalid("block entity NBT coordinate mismatch");}
        }
        match tag { NbtTag::Compound(c)=>Ok(c), _=>invalid("block entity NBT root") }
}
pub(crate) fn exact_state(s:&str)->Result<u32>{
    use arrow_protocol::generated::{block_state_info,resolve_block_state};
    text(s,MAX_STATE_BYTES)?;
    let (name,properties)=if let Some((name,raw))=s.split_once('['){
        let raw=raw.strip_suffix(']').ok_or(WalError::Invalid("state property syntax"))?;
        if raw.is_empty(){return invalid("empty state property list");}
        (name,Some(raw))
    }else{(s,None)};
    if !name.contains(':')||name.is_empty(){return invalid("noncanonical state identifier");}
    let mut props=BTreeMap::new();
    if let Some(raw)=properties{
        for p in raw.split(','){
            let(k,v)=p.split_once('=').ok_or(WalError::Invalid("state property syntax"))?;
            if k.is_empty()||v.is_empty()||props.insert(k,v).is_some(){return invalid("duplicate/empty state property");}
        }
    }
    let rows:Vec<_>=props.iter().map(|(&k,&v)|(k,v)).collect();
    let id=resolve_block_state(name,&rows).ok_or(WalError::Invalid("unregistered block state"))?;
    let (actual,actual_props)=block_state_info(id).ok_or(WalError::Invalid("unregistered block state id"))?;
    if actual!=name||actual_props.len()!=props.len()||actual_props.iter().any(|(k,v)|props.get(k)!=Some(v)){
        return invalid("incomplete or mismatched canonical block properties");
    }
    u32::try_from(id).map_err(|_|WalError::Invalid("block state id"))
}
fn canonical_state_id(id:u32)->Result<String>{
    let signed=i32::try_from(id).map_err(|_|WalError::Invalid("block state id"))?;
    let (name,properties)=arrow_protocol::generated::block_state_info(signed)
        .ok_or(WalError::Invalid("unregistered block state id"))?;
    let mut state=name.to_owned();
    if !properties.is_empty(){
        state.push('[');
        for (i,(k,v)) in properties.iter().enumerate(){
            if i!=0{state.push(',');}
            state.push_str(k);state.push('=');state.push_str(v);
        }
        state.push(']');
    }
    if exact_state(&state)?!=id{return invalid("generated block state identity");}
    Ok(state)
}
fn find_chunk(a:&mut super::container::ArwArchiveInput,cx:i32,cz:i32)->Result<&mut super::container::ArwChunkInput>{
    a.chunks.iter_mut().find(|c|c.cx==cx&&c.cz==cz).ok_or(WalError::Invalid("edit absent chunk"))
}
fn set_archive_block(c:&mut super::container::ArwChunkInput,lx:u8,y:i16,lz:u8,state:&str)->Result<()>{
    use super::container::ChunkBlockSectionInput as S;
    exact_state(state)?;local(lx,y,lz)?;
    let sy=(i32::from(y).div_euclid(16)+4)as usize;
    let i=crate::section_block_index(usize::from(lx),i32::from(y).rem_euclid(16)as usize,usize::from(lz));
    let s=c.block_sections.get(sy).ok_or(WalError::Invalid("archive section missing"))?;
    let prior=match s{S::Uniform(n)=>*n,S::Dense(v)=>v[i]};
    let prior_state=c.block_palette.get(prior).ok_or(WalError::Corrupt("archive palette index"))?;
    if exact_state(prior_state)?==exact_state(state)?{return Ok(());}
    let x=c.cx.checked_mul(16).and_then(|v|v.checked_add(i32::from(lx))).ok_or(WalError::Invalid("absolute x overflow"))?;
    let z=c.cz.checked_mul(16).and_then(|v|v.checked_add(i32::from(lz))).ok_or(WalError::Invalid("absolute z overflow"))?;
    // The complete authoritative block-state/BE compatibility and lifecycle
    // table is not supplied. Do not infer compatibility from a block name.
    // Explicit prior removal or a native lifecycle-aware transaction needed.
    if c.block_entities.iter().any(|e|(e.x,e.y,e.z)==(x,i32::from(y),z)){
        return invalid("block edit requires existing block entity lifecycle");
    }
    let index=if let Some(i)=c.block_palette.iter().position(|v|v==state){i}else{
        if c.block_palette.len()>=MAX_PALETTE{return Err(WalError::Limit("archive block palette"));}
        let i=c.block_palette.len();c.block_palette.push(state.to_owned());i
    };
    let s=c.block_sections.get_mut(sy).ok_or(WalError::Invalid("archive section missing"))?;
    match s{S::Uniform(n)=>{let mut v=Box::new([*n;4096]);v[i]=index;*s=S::Dense(v);},S::Dense(v)=>v[i]=index}
    Ok(())
}
fn scene_roots(bytes:Option<&[u8]>)->Result<Vec<super::display_scene::DisplaySceneEntity>>{
    let Some(bytes)=bytes else{return Ok(Vec::new());};
    let s=super::display_scene::DisplayScene::decode(bytes).map_err(|_|WalError::Corrupt("display scene decode"))?;
    Ok(s.chunk_buckets.into_values().flatten().chain(s.macro_displays.into_iter().map(|m|m.entity)).collect())
}
fn validate_display_roots(region:RegionCoord,roots:&[super::display_scene::DisplaySceneEntity])->Result<()>{
    use super::display_scene::{live_anchor_chunk,validate_live};
    let mut ids=BTreeSet::new();for root in roots{
        let anchor=live_anchor_chunk(root).ok_or(WalError::Invalid("unindexable display anchor"))?;
        if RegionCoord::from_chunk(anchor.0,anchor.1)!=region{return invalid("display root outside region");}
        validate_live(root).map_err(|_|WalError::Invalid("display live shape"))?;
        let mut stack=vec![root];while let Some(e)=stack.pop(){
            let id=e.uuid.ok_or(WalError::Invalid("display graph UUID missing"))?;
            if id==[0;16]||!ids.insert(id){return invalid("duplicate display graph UUID");}
            stack.extend(e.passengers.iter());
        }
    }Ok(())
}
fn encode_scene_roots(roots:Vec<super::display_scene::DisplaySceneEntity>)->Result<Option<Vec<u8>>>{
    if roots.is_empty(){return Ok(None);}
    super::display_scene::DisplayScene::from_entities(roots).encode().map(Some).map_err(|_|WalError::Invalid("display scene encoding"))
}
fn same_archive(a:&super::container::ArwArchiveInput,b:&super::container::ArwArchiveInput)->Result<bool>{
    use super::container::{ChunkBlockSectionInput as S,ChunkBiomeSectionInput as B};
    if a.flags!=b.flags||a.source_fingerprint!=b.source_fingerprint||a.data_version!=b.data_version
        ||a.section_min_y!=b.section_min_y||a.section_count!=b.section_count||a.chunks.len()!=b.chunks.len(){return Ok(false);}
    let by:BTreeMap<_,_>=b.chunks.iter().map(|c|((c.cx,c.cz),c)).collect();
    for c in &a.chunks{
        let Some(d)=by.get(&(c.cx,c.cz))else{return Ok(false);};
        if c.block_sections.len()!=d.block_sections.len()||c.biome_sections.len()!=d.biome_sections.len()
            ||c.light_payload!=d.light_payload||c.wire_payload!=d.wire_payload{return Ok(false);}
        let cp=c.block_palette.iter().map(|s|exact_state(s)).collect::<Result<Vec<_>>>()?;
        let dp=d.block_palette.iter().map(|s|exact_state(s)).collect::<Result<Vec<_>>>()?;
        for (x,y)in c.block_sections.iter().zip(&d.block_sections){
            for i in 0..4096{
                let n=match x{S::Uniform(n)=>*n,S::Dense(v)=>v[i]};
                let m=match y{S::Uniform(n)=>*n,S::Dense(v)=>v[i]};
                if cp.get(n).ok_or(WalError::Corrupt("canonical block palette"))?
                    !=dp.get(m).ok_or(WalError::Corrupt("canonical block palette"))?{return Ok(false);}
            }
        }
        for(x,y)in c.biome_sections.iter().zip(&d.biome_sections){
            for i in 0..64{
                let n=match x{B::Uniform(n)=>*n,B::Dense(v)=>v[i]};
                let m=match y{B::Uniform(n)=>*n,B::Dense(v)=>v[i]};
                if c.biome_palette.get(n).ok_or(WalError::Corrupt("canonical biome palette"))?
                    !=d.biome_palette.get(m).ok_or(WalError::Corrupt("canonical biome palette"))?{return Ok(false);}
            }
        }
        let cx:BTreeMap<_,_>=c.block_entities.iter().map(|e|((e.x,e.y,e.z),e)).collect();
        let dx:BTreeMap<_,_>=d.block_entities.iter().map(|e|((e.x,e.y,e.z),e)).collect();
        if cx!=dx{return Ok(false);}
    }
    Ok(encode_scene_roots(scene_roots(a.display_scene_bytes.as_deref())?)?
        ==encode_scene_roots(scene_roots(b.display_scene_bytes.as_deref())?)?)
}

/// Directory durability is NOT established by sync_all on files alone.
pub trait DirectorySync:Send+Sync{fn sync_dir(&self,dir:&Path)->WalResult<()>;}
pub struct StdDirectorySync;
impl DirectorySync for StdDirectorySync{
    fn sync_dir(&self,dir:&Path)->WalResult<()>{
        #[cfg(unix)]{File::open(dir)?.sync_all()?;Ok(())}
        #[cfg(not(unix))]{
            // Verify the target before reporting the missing platform
            // durability provider; no directory mutation has occurred.
            if !fs::symlink_metadata(dir)?.is_dir(){
                return Err(WalError::Invalid("WAL barrier target is not a directory"));
            }
            Err(WalError::DurabilityUnavailable("native durable directory provider required"))
        }
    }
}

#[derive(Debug,Clone,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest{
    magic:String,version:u16,coord:RegionCoord,generation:u64,attempt:u64,through:u64,published_seq:u64,
    base_len:u64,base_sha:Hash,wal_seed_len:u64,wal_seed_sha:Hash,ack_seed_len:u64,ack_seed_sha:Hash,parent_sha:Hash,
    // Omitted for legacy manifests so their exact checksum serialization
    // and parent hashes remain valid.
    #[serde(default,skip_serializing_if="Option::is_none")]
    schema:Option<WalSchemaBinding>,
}
#[derive(Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope{manifest:Manifest,checksum:Hash}
#[derive(Clone)]
struct Paths{base:PathBuf,wal:PathBuf,ack:PathBuf}
fn generation_paths(dir:&Path,c:RegionCoord,g:u64,a:u64)->Paths{
    let base=if g==0{region_arw_path(dir,c)}else{dir.join(format!("{}.g{g:020}.{a:016x}.arw",stem(c)))};
    let wal=if g==0{region_wal_path(dir,c)}else{base.with_extension("arw.wal")};let ack=wal.with_extension("wal.ack");Paths{base,wal,ack}
}
fn manifest_path(dir:&Path,c:RegionCoord,g:u64)->PathBuf{dir.join(format!("{}.arw.g{g:020}.manifest",stem(c)))}
fn regular(p:&Path)->Result<u64>{let m=fs::symlink_metadata(p)?;if !m.file_type().is_file(){return corrupt("not a regular region file");}Ok(m.len())}
fn existing(p:&Path)->Result<bool>{match fs::symlink_metadata(p){Ok(_)=>Ok(true),Err(e)if e.kind()==io::ErrorKind::NotFound=>Ok(false),Err(e)=>Err(e.into())}}
fn manifest_bytes(m:&Manifest)->Result<Vec<u8>>{
    let data=serde_json::to_vec(m).map_err(|_|WalError::Corrupt("manifest serialize"))?;
    let b=serde_json::to_vec(&Envelope{manifest:m.clone(),checksum:sha(&data)}).map_err(|_|WalError::Corrupt("manifest envelope"))?;
    limit(b.len(),MAX_MANIFEST_BYTES as usize,"manifest")?;Ok(b)
}
fn read_manifest(p:&Path)->Result<(Manifest,Hash)>{
    let n=regular(p)?;if n>MAX_MANIFEST_BYTES{return corrupt("manifest size");}let mut f=File::open(p)?;let b=read_exact_at(&mut f,0,n as usize)?;
    let e:Envelope=serde_json::from_slice(&b).map_err(|_|WalError::Corrupt("manifest decode"))?;
    let data=serde_json::to_vec(&e.manifest).map_err(|_|WalError::Corrupt("manifest checksum encode"))?;
    if e.checksum!=sha(&data){return corrupt("manifest checksum");}Ok((e.manifest,sha(&b)))
}
fn latest(dir:&Path,c:RegionCoord)->Result<Option<(Manifest,Hash)>>{
    let prefix=format!("{}.arw.g",stem(c));let mut gs=BTreeSet::new();
    for (idx,entry) in fs::read_dir(dir)?.enumerate(){if idx>=MAX_DIRECTORY_ENTRIES{return Err(WalError::Limit("region directory entries"));}let e=entry?;let name=e.file_name();if let Some(n)=name.to_str() && let Some(g)=n.strip_prefix(&prefix).and_then(|v|v.strip_suffix(".manifest")){
        if g.len()!=20||!g.bytes().all(|b|b.is_ascii_digit()){return corrupt("manifest name");}let g=g.parse::<u64>().map_err(|_|WalError::Corrupt("manifest generation"))?;
        if g>=MAX_GENERATIONS{return Err(WalError::Limit("generation count"));}gs.insert(g);
    }}
    let mut prev:Option<(Manifest,Hash)>=None;
    for (i,g) in gs.into_iter().enumerate(){if g!=i as u64{return corrupt("manifest lineage gap");}
        let(m,h)=read_manifest(&manifest_path(dir,c,g))?;
        if m.magic!="ARWGEN01"||m.version!=1||m.coord!=c||m.generation!=g||m.published_seq<m.through||
            m.base_len==0||m.base_len>MAX_BASE_BYTES||m.wal_seed_len<wal_header_len(m.schema) as u64||m.wal_seed_len>MAX_WAL_BYTES||
            m.ack_seed_len<ACK_HEADER as u64||m.ack_seed_len>ACK_HEADER as u64+MAX_RECORDS as u64*ACK_LEN as u64||
            !(m.ack_seed_len-ACK_HEADER as u64).is_multiple_of(ACK_LEN as u64){return corrupt("manifest shape");}
        match &prev{
            None if m.through!=0||m.published_seq!=0||m.attempt!=0||m.parent_sha!=[0;32]||
                m.wal_seed_len!=wal_header_len(m.schema) as u64||m.ack_seed_len!=ACK_HEADER as u64=>return corrupt("invalid bootstrap"),
            Some((_,ph)) if m.parent_sha!=*ph=>return corrupt("manifest lineage"),
            Some((p,_)) if m.schema!=p.schema=>{
                // A schema-only generation is legal only at the identical
                // fully compacted logical cut, with no carried live records.
                let checkpoint=usize::from(m.through>0);
                if m.schema.is_none()||m.through!=p.through||m.published_seq!=m.through||p.published_seq!=p.through
                    ||m.wal_seed_len!=(wal_header_len(m.schema)+checkpoint*(REC_OVERHEAD+8)) as u64
                    ||m.ack_seed_len!=(ACK_HEADER+checkpoint*ACK_LEN) as u64
                    ||m.base_len!=p.base_len||m.base_sha!=p.base_sha{return corrupt("schema upgrade lineage");}
            },
            Some((p,_))if m.through<=p.through||m.through<p.published_seq=>return corrupt("manifest lineage"),
            _=>{}
        }prev=Some((m,h));
    }Ok(prev)
}
fn hash_prefix(p:&Path,n:u64)->Result<Hash>{
    if regular(p)?<n{return corrupt("file shorter than manifest prefix");}let mut f=File::open(p)?;let mut left=n;let mut h=Sha256::new();let mut b=[0;65536];
    while left>0{let n=left.min(b.len() as u64) as usize;f.read_exact(&mut b[..n])?;h.update(&b[..n]);left-=n as u64;}Ok(h.finalize().into())
}
fn verify_base(p:&Path,m:&Manifest)->Result<()>{if regular(p)?!=m.base_len||hash_prefix(p,m.base_len)?!=m.base_sha{return corrupt("base digest/length");}Ok(())}
fn write_new(p:&Path,b:&[u8])->Result<File>{let mut f=OpenOptions::new().read(true).write(true).create_new(true).open(p)?;f.write_all(b)?;f.sync_all()?;Ok(f)}
struct GenerationIdentity{coord:RegionCoord,generation:u64,attempt:u64}
fn make_manifest(dir:&Path,p:&Paths,identity:GenerationIdentity,through:u64,last:u64,parent:Hash,schema:Option<WalSchemaBinding>)->Result<Manifest>{
    let GenerationIdentity{coord:c,generation:g,attempt:a}=identity;
    let base_len=regular(&p.base)?;let wal_seed_len=regular(&p.wal)?;let ack_seed_len=regular(&p.ack)?;
    let expected=generation_paths(dir,c,g,a);
    if p.base!=expected.base||p.wal!=expected.wal||p.ack!=expected.ack{
        return Err(WalError::Conflict("generation artifacts outside exact region namespace"));
    }
    if through>last{return Err(WalError::Conflict("published sequence before compacted cut"));}
    if base_len==0||base_len>MAX_BASE_BYTES||wal_seed_len<wal_header_len(schema) as u64||wal_seed_len>MAX_WAL_BYTES
        ||ack_seed_len<ACK_HEADER as u64||ack_seed_len>ACK_HEADER as u64+MAX_RECORDS as u64*ACK_LEN as u64
        ||!(ack_seed_len-ACK_HEADER as u64).is_multiple_of(ACK_LEN as u64){
        return Err(WalError::Limit("generation bytes or incomplete acknowledgement frame"));
    }
    Ok(Manifest{magic:"ARWGEN01".into(),version:1,coord:c,generation:g,attempt:a,through,published_seq:last,base_len,base_sha:hash_prefix(&p.base,base_len)?,
        wal_seed_len,wal_seed_sha:hash_prefix(&p.wal,wal_seed_len)?,ack_seed_len,ack_seed_sha:hash_prefix(&p.ack,ack_seed_len)?,parent_sha:parent,schema})
}
fn publish(dir:&Path,m:&Manifest,d:&dyn DirectorySync)->Result<Hash>{
    let final_path=manifest_path(dir,m.coord,m.generation);let temp=dir.join(format!("{}.arw.g{:020}.{:016x}.manifest.tmp",stem(m.coord),m.generation,m.attempt));
    if existing(&final_path)?{return Err(WalError::Conflict("manifest generation already exists"));}
    let b=manifest_bytes(m)?;drop(write_new(&temp,&b)?);d.sync_dir(dir)?; // persist all immutable generation files+temp
    // Destination is NEW and owner lease is held; no Windows replace-existing
    // assumption, no remove-first. Atomic same-directory rename required.
    fs::rename(&temp,&final_path).map_err(|e|WalError::Uncertain(e.to_string()))?;
    d.sync_dir(dir).map_err(|e|WalError::Uncertain(e.to_string()))?;Ok(sha(&b))
}
fn lock_region(dir:&Path,c:RegionCoord,d:&dyn DirectorySync)->Result<File>{
    d.sync_dir(dir)?; // unsupported durability fails BEFORE creating/modifying files
    let p=dir.join(format!("{}.arw.lock",stem(c)));
    if existing(&p)?{regular(&p)?;}
    let f=OpenOptions::new().read(true).write(true).create(true).truncate(false).open(p)?;
    f.try_lock().map_err(|e|WalError::Lease(format!("{e:?}")))?;d.sync_dir(dir)?;Ok(f)
}
fn choose_attempt(dir:&Path,c:RegionCoord,g:u64)->Result<u64>{
    let seed=SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_|WalError::Conflict("system clock"))?.as_nanos() as u64;
    for j in 0..1024u64{let a=seed.wrapping_add(j);let p=generation_paths(dir,c,g,a);
        if !existing(&p.base)?&&!existing(&p.wal)?&&!existing(&p.ack)?{return Ok(a);}
    }Err(WalError::Conflict("orphan generation path capacity"))
}
fn validate_transition(v:&dyn WalValidation,c:RegionCoord,base:&Path,o:&RegionWalOverlay,op:&WalOp)->Result<()>{
    op.validate(c)?;o.precheck(op)?;
    match op{
        WalOp::SetBlockId{state_id,..}=>v.validate_block_state_id(o.schema.ok_or(WalError::Invalid("integer WAL operation requires schema binding"))?,*state_id)?,
        WalOp::SetBlockIdBatch{palette,..}=>{
            let schema=o.schema.ok_or(WalError::Invalid("integer WAL operation requires schema binding"))?;
            for &id in palette{v.validate_block_state_id(schema,id)?;}
        },
        _=>{}
    }
    v.validate_op(c,base,o,op)
}
fn read_receipt(b:&[u8])->Result<(u64,u64,Hash)>{
    if b.len()!=ACK_LEN{return corrupt("receipt size");}let mut r=Reader{left:b};let s=r.u64()?;let end=r.u64()?;let hash=r.fixed()?;let crc=r.u32()?;
    if crc32(&b[..ACK_LEN-4])!=crc{return corrupt("receipt CRC");}Ok((s,end,hash))
}
/// Validates a suffix that is provably NOT acknowledged. The single writer
/// stops at first IO error, so any additional record bytes are corruption.
fn uncommitted_tail(f:&mut File,c:RegionCoord,start:u64,len:u64,next:u64,schema:Option<WalSchemaBinding>)->Result<bool>{
    if len==0{return Ok(false);}
    if len>MAX_PAYLOAD as u64+REC_OVERHEAD as u64{return corrupt("multiple/unbounded uncommitted records");}
    if len<REC_HEAD as u64{return Ok(true);}
    let h=read_exact_at(f,start,REC_HEAD)?;let mut r=Reader{left:&h};let seq=r.u64()?;let tag=r.u8()?;let n=r.count(MAX_PAYLOAD)?;
    if seq!=next||!((1..=8).contains(&tag)||schema.is_some()&&matches!(tag,10..=12)){return corrupt("uncommitted record identity");}
    let total=(REC_OVERHEAD+n) as u64;if len>total{return corrupt("corruption before physical end");}
    if len<total{return Ok(true);}
    let b=read_exact_at(f,start,total as usize)?;let expected=u32::from_le_bytes(b[b.len()-4..].try_into().map_err(|_|WalError::Corrupt("tail CRC bytes"))?);
    if crc32(&b[..b.len()-4])!=expected{return Ok(true);}decode_record(c,&b)?;Ok(false)
}
fn recover(c:RegionCoord,m:&Manifest,p:&Paths,v:&dyn WalValidation,requested_schema:Option<WalSchemaBinding>)->Result<(File,File,RegionWalOverlay,WalReplayReport,u64,u64)>{
    let mismatch=m.schema!=requested_schema;
    if mismatch&&requested_schema.is_none(){return invalid("WAL v2 requires explicit schema binding");}
    verify_base(&p.base,m)?;
    if !mismatch{v.validate_base_file(c,&p.base)?;}
    let wal_len=regular(&p.wal)?;let ack_len=regular(&p.ack)?;
    if wal_len>MAX_WAL_BYTES||ack_len>ACK_HEADER as u64+MAX_RECORDS as u64*ACK_LEN as u64{return Err(WalError::Limit("WAL/receipt size"));}
    if hash_prefix(&p.wal,m.wal_seed_len)?!=m.wal_seed_sha||hash_prefix(&p.ack,m.ack_seed_len)?!=m.ack_seed_sha{return corrupt("generation seed digest");}
    let mut wal=OpenOptions::new().read(true).write(true).open(&p.wal)?;let mut ack=OpenOptions::new().read(true).write(true).open(&p.ack)?;
    if read_wal_schema(&mut wal,c)?!=m.schema||read_exact_at(&mut ack,0,ACK_HEADER)?!=ack_header(c,m.generation){return corrupt("header magic/version/region/generation/schema");}
    let count=((ack_len-ACK_HEADER as u64)/ACK_LEN as u64) as usize;let ack_end=ACK_HEADER as u64+count as u64*ACK_LEN as u64;
    let mut off=wal_header_len(m.schema) as u64;let mut o=RegionWalOverlay::at(m.through,m.schema);
    let mut seq=if m.through==0{1}else{m.through};let mut last=m.through;
    if m.through!=0&&count==0{return corrupt("missing checkpoint receipt");}
    for idx in 0..count{
        let a=read_exact_at(&mut ack,ACK_HEADER as u64+idx as u64*ACK_LEN as u64,ACK_LEN)?;let(s,end,hash)=read_receipt(&a)?;
        let n=end.checked_sub(off).ok_or(WalError::Corrupt("receipt offset"))?;
        if s!=seq||end>wal_len||n<REC_OVERHEAD as u64||n>MAX_PAYLOAD as u64+REC_OVERHEAD as u64{return corrupt("acknowledged record bounds/sequence");}
        let b=read_exact_at(&mut wal,off,n as usize)?;if sha(&b)!=hash{return corrupt("acknowledged record digest");}
        let rec=decode_record(c,&b).map_err(|_|WalError::Corrupt("invalid acknowledged record"))?;
        if rec.op.requires_schema()&&m.schema.is_none(){return corrupt("integer WAL operation without schema binding");}
        if rec.seq!=s{return corrupt("receipt sequence mismatch");}
        if idx==0&&m.through>0{if rec.op!=(WalOp::Checkpoint{compacted_through_seq:m.through}){return corrupt("checkpoint/base mismatch");}}
        else{
            if mismatch&&matches!(&rec.op,WalOp::Checkpoint{..}){return corrupt("unexpected checkpoint");}
            last=rec.seq;
            // On a schema mismatch inspect the actual committed framing
            // only. Never interpret old IDs through a new validator.
            if !mismatch{validate_transition(v,c,&p.base,&o,&rec.op)?;o.apply(rec);}
        }
        off=end;if idx+1<count{seq=seq.checked_add(1).ok_or(WalError::Corrupt("sequence overflow"))?;}
    }
    if last<m.published_seq||off<m.wal_seed_len||ack_end<m.ack_seed_len{return corrupt("missing published prefix");}
    if mismatch&&last!=m.through{return Err(WalError::SchemaUpgradeRequiresCompaction);}
    if mismatch{v.validate_base_file(c,&p.base)?;}
    let tail=wal_len-off;let ack_tail=ack_len-ack_end;
    if ack_tail>0&&tail==0{return corrupt("receipt suffix without WAL record");}
    let torn=if tail>0{let next=last.checked_add(1).ok_or(WalError::Corrupt("sequence overflow"))?;uncommitted_tail(&mut wal,c,off,tail,next,m.schema)?}else{false};
    // Empty schema upgrades preserve the old generation byte-for-byte,
    // including any provably uncommitted tail. Same-schema recovery retains
    // the original truncation protocol.
    if !mismatch{
        if ack_tail>0{ack.set_len(ack_end)?;ack.sync_all()?;}
        if tail>0{wal.set_len(off)?;wal.sync_all()?;}
    }
    let report=WalReplayReport{valid_records:count,last_seq:last,compacted_through_seq:m.through,
        truncated_tail_bytes:if mismatch{0}else{tail as usize},corrupt_tail_detected:torn||ack_tail>0};
    Ok((wal,ack,o,report,off,ack_end))
}

/// Exact flushed physical cut, minted only while RegionWalWriter owns the
/// process-exclusive region lease and its active WAL/ACK handles. SHA-256
/// commits to the versioned stream documented in flush_verified_digest.
#[derive(Debug)]
pub struct FlushedRegionCut {
    region:RegionCoord,generation:u64,durable_seq:u64,wal_bytes:u64,ack_bytes:u64,
    manifest_sha256:Hash,base_sha256:Hash,sha256:Hash,
}
impl FlushedRegionCut {
    pub fn region(&self)->RegionCoord{self.region}
    pub fn generation(&self)->u64{self.generation}
    pub fn durable_seq(&self)->u64{self.durable_seq}
    pub fn wal_bytes(&self)->u64{self.wal_bytes}
    pub fn ack_bytes(&self)->u64{self.ack_bytes}
    pub fn manifest_sha256(&self)->Hash{self.manifest_sha256}
    pub fn base_sha256(&self)->Hash{self.base_sha256}
    pub fn sha256(&self)->Hash{self.sha256}
}
fn hash_owned_prefix(file:&mut File,n:u64)->Result<Hash>{
    if file.metadata()?.len()<n{return corrupt("owned file shorter than digest prefix");}
    file.seek(SeekFrom::Start(0))?;let mut left=n;let mut h=Sha256::new();let mut buf=[0;65536];
    while left>0{let k=left.min(buf.len()as u64)as usize;file.read_exact(&mut buf[..k])?;h.update(&buf[..k]);left-=k as u64;}
    Ok(h.finalize().into())
}

pub struct RegionWalWriter{
    dir:PathBuf,coord:RegionCoord,paths:Paths,m:Manifest,manifest_sha:Hash,_lease:File,
    wal:File,ack:File,wal_end:u64,ack_end:u64,overlay:RegionWalOverlay,poisoned:bool,
    validator:Arc<dyn WalValidation>,durability:Arc<dyn DirectorySync>,plan:Mutex<Option<CompactionPlan>>,
}
impl RegionWalWriter{
    /// Explicit fresh bootstrap only. Existing legacy ARW/WAL without manifest
    /// needs a separate validated offline import; never infer through_seq=0.
    pub fn create(dir:&Path,c:RegionCoord,base_bytes:&[u8],validator:Arc<dyn WalValidation>,durability:Arc<dyn DirectorySync>)->Result<(Self,WalReplayReport)>{
        Self::create_bound(dir,c,base_bytes,None,validator,durability)
    }
    pub fn create_v2(dir:&Path,c:RegionCoord,base_bytes:&[u8],schema:WalSchemaBinding,validator:Arc<dyn WalValidation>,durability:Arc<dyn DirectorySync>)->WalResult<(Self,WalReplayReport)>{
        Self::create_bound(dir,c,base_bytes,Some(schema),validator,durability)
    }
    fn create_bound(dir:&Path,c:RegionCoord,base_bytes:&[u8],schema:Option<WalSchemaBinding>,validator:Arc<dyn WalValidation>,durability:Arc<dyn DirectorySync>)->Result<(Self,WalReplayReport)>{
        let dir=dir.canonicalize()?;let lease=lock_region(&dir,c,durability.as_ref())?;
        if latest(&dir,c)?.is_some(){return Err(WalError::Conflict("region already initialized"));}
        if base_bytes.is_empty()||base_bytes.len() as u64>MAX_BASE_BYTES{return Err(WalError::Limit("base bytes"));}
        validator.validate_base_bytes(c,base_bytes)?;let p=generation_paths(&dir,c,0,0);
        if existing(&p.base)?||existing(&p.wal)?||existing(&p.ack)?{return Err(WalError::MissingManifest);}
        drop(write_new(&p.base,base_bytes)?);let wal=write_new(&p.wal,&bound_header(c,schema))?;let ack=write_new(&p.ack,&ack_header(c,0))?;
        validator.validate_base_file(c,&p.base)?;let m=make_manifest(&dir,&p,GenerationIdentity{coord:c,generation:0,attempt:0},0,0,[0;32],schema)?;let manifest_sha=publish(&dir,&m,durability.as_ref())?;
        let report=WalReplayReport{valid_records:0,last_seq:0,compacted_through_seq:0,truncated_tail_bytes:0,corrupt_tail_detected:false};
        Ok((Self{dir,coord:c,paths:p,m,manifest_sha,_lease:lease,wal,ack,wal_end:wal_header_len(schema) as u64,ack_end:ACK_HEADER as u64,
            overlay:RegionWalOverlay::at(0,schema),poisoned:false,validator,durability,plan:Mutex::new(None)},report))
    }
    pub fn open(dir:&Path,c:RegionCoord,validator:Arc<dyn WalValidation>,durability:Arc<dyn DirectorySync>)->Result<(Self,WalReplayReport)>{
        Self::open_bound(dir,c,None,validator,durability)
    }
    pub fn open_v2(dir:&Path,c:RegionCoord,schema:WalSchemaBinding,validator:Arc<dyn WalValidation>,durability:Arc<dyn DirectorySync>)->WalResult<(Self,WalReplayReport)>{
        Self::open_bound(dir,c,Some(schema),validator,durability)
    }
    fn open_bound(dir:&Path,c:RegionCoord,schema:Option<WalSchemaBinding>,validator:Arc<dyn WalValidation>,durability:Arc<dyn DirectorySync>)->Result<(Self,WalReplayReport)>{
        let dir=dir.canonicalize()?;let lease=lock_region(&dir,c,durability.as_ref())?;
        let(m,manifest_sha)=latest(&dir,c)?.ok_or(WalError::MissingManifest)?;let p=generation_paths(&dir,c,m.generation,m.attempt);
        let(wal,ack,overlay,mut report,wal_end,ack_end)=recover(c,&m,&p,validator.as_ref(),schema)?;
        let mut writer=Self{dir,coord:c,paths:p,m,manifest_sha,_lease:lease,wal,ack,wal_end,ack_end,overlay,poisoned:false,validator,durability,plan:Mutex::new(None)};
        if writer.m.schema!=schema{
            let schema=schema.ok_or(WalError::Invalid("WAL v2 requires explicit schema binding"))?;
            writer.upgrade_empty(schema)?;
            report.valid_records=usize::from(writer.m.through>0);
        }
        Ok((writer,report))
    }
    /// Recover proved that the durable prefix contains only the compacted
    /// cut, with no live edits. Publish a new immutable generation under
    /// the same process lease; the original base, WAL, and ACK stay intact.
    fn upgrade_empty(&mut self,schema:WalSchemaBinding)->Result<()>{
        let through=self.m.through;
        if self.last_seq()!=through||self.overlay.pending_edit_count!=0||self.m.published_seq!=through{
            return Err(WalError::SchemaUpgradeRequiresCompaction);
        }
        let g=self.generation().checked_add(1).ok_or(WalError::Limit("generation"))?;
        if g>=MAX_GENERATIONS{return Err(WalError::Limit("generation retention"));}
        let a=choose_attempt(&self.dir,self.coord,g)?;let p=generation_paths(&self.dir,self.coord,g,a);
        verify_base(&self.paths.base,&self.m)?;
        let mut base=OpenOptions::new().write(true).create_new(true).open(&p.base)?;
        let mut old=File::open(&self.paths.base)?.take(self.m.base_len+1);
        if io::copy(&mut old,&mut base)?!=self.m.base_len{return corrupt("schema upgrade base length");}
        base.sync_all()?;drop(base);verify_base(&p.base,&self.m)?;self.validator.validate_base_file(self.coord,&p.base)?;
        let schema=Some(schema);
        let mut wal=write_new(&p.wal,&bound_header(self.coord,schema))?;
        let mut ack=write_new(&p.ack,&ack_header(self.coord,g))?;
        let mut off=wal_header_len(schema) as u64;let mut aoff=ACK_HEADER as u64;
        if through>0{
            let checkpoint=WalRecord{seq:through,op:WalOp::Checkpoint{compacted_through_seq:through}};
            let bytes=encode_record(self.coord,&checkpoint)?;
            off+=bytes.len() as u64;aoff+=ACK_LEN as u64;
            wal.write_all(&bytes)?;ack.write_all(&receipt(through,off,&bytes))?;
        }
        wal.sync_all()?;ack.sync_all()?;
        let m=make_manifest(&self.dir,&p,GenerationIdentity{coord:self.coord,generation:g,attempt:a},through,through,self.manifest_sha,schema)?;
        let manifest_sha=publish(&self.dir,&m,self.durability.as_ref())?;
        self.paths=p;self.m=m;self.manifest_sha=manifest_sha;
        self.wal=wal;self.ack=ack;self.wal_end=off;self.ack_end=aoff;
        self.overlay=RegionWalOverlay::at(through,schema);
        Ok(())
    }
    pub fn schema_binding(&self)->Option<WalSchemaBinding>{self.m.schema}
    pub fn overlay(&self)->&RegionWalOverlay{&self.overlay}
    pub fn active_base_path(&self)->&Path{&self.paths.base}
    pub fn active_wal_path(&self)->&Path{&self.paths.wal}
    pub fn last_seq(&self)->u64{self.overlay.last_seq}
    pub fn generation(&self)->u64{self.m.generation}
    pub fn wal_bytes(&self)->u64{self.wal_end}
    pub fn is_poisoned(&self)->bool{self.poisoned}
    fn healthy(&self)->Result<()>{if self.poisoned{Err(WalError::Poisoned)}else{Ok(())}}
    fn uncertain<T>(&mut self,e:io::Error)->Result<T>{self.poisoned=true;Err(WalError::Uncertain(e.to_string()))}
    /// Caller publishes live state only after the durable receipt. Each op
    /// is atomic individually; multi-record game transactions need their
    /// own native transaction/intent contract, not implied by this API.
    pub fn append(&mut self,op:WalOp)->Result<u64>{
        self.healthy()?;
        validate_transition(self.validator.as_ref(),self.coord,&self.paths.base,&self.overlay,&op)?;
        let seq=self.last_seq().checked_add(1).ok_or(WalError::Limit("sequence"))?;let rec=WalRecord{seq,op};let b=encode_record(self.coord,&rec)?;
        let end=self.wal_end.checked_add(b.len() as u64).ok_or(WalError::Limit("WAL offset"))?;
        let ack_end=self.ack_end.checked_add(ACK_LEN as u64).ok_or(WalError::Limit("receipt offset"))?;
        if end>MAX_WAL_BYTES||ack_end>ACK_HEADER as u64+MAX_RECORDS as u64*ACK_LEN as u64{return Err(WalError::Limit("WAL full, compact"));}
        let a=receipt(seq,end,&b);
        let io_result=(||->io::Result<()>{
            if self.wal.metadata()?.len()!=self.wal_end||self.ack.metadata()?.len()!=self.ack_end{return Err(io::Error::new(io::ErrorKind::InvalidData,"unexpected region file growth/shrink"));}
            self.wal.seek(SeekFrom::Start(self.wal_end))?;self.wal.write_all(&b)?;self.wal.sync_all()?;
            self.ack.seek(SeekFrom::Start(self.ack_end))?;self.ack.write_all(&a)?;self.ack.sync_all()?;Ok(())
        })();if let Err(e)=io_result{return self.uncertain(e);}
        self.wal_end=end;self.ack_end=ack_end;self.overlay.apply(rec);Ok(seq)
    }
    pub fn flush(&mut self)->Result<u64>{self.healthy()?;let result=(||->io::Result<()>{
        if self.wal.metadata()?.len()!=self.wal_end||self.ack.metadata()?.len()!=self.ack_end{return Err(io::Error::new(io::ErrorKind::InvalidData,"unexpected region length"));}
        self.wal.sync_all()?;self.ack.sync_all()
    })();if let Err(e)=result{return self.uncertain(e);}Ok(self.last_seq())}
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
    pub fn flush_verified_digest(&mut self)->Result<FlushedRegionCut>{
        let seq=self.flush()?;
        let result=self.digest_flushed_cut(seq);
        if result.is_err(){self.poisoned=true;}
        result
    }
    fn digest_flushed_cut(&mut self,seq:u64)->Result<FlushedRegionCut>{
        let(active,manifest_sha)=latest(&self.dir,self.coord)?.ok_or(WalError::MissingManifest)?;
        if active.generation!=self.m.generation||active.attempt!=self.m.attempt||manifest_sha!=self.manifest_sha
            || seq!=self.last_seq()||seq<self.m.published_seq{return corrupt("flush manifest/generation/sequence changed");}
        if regular(&self.paths.base)?!=self.m.base_len{return corrupt("flushed base length");}
        if self.wal.metadata()?.len()!=self.wal_end||self.ack.metadata()?.len()!=self.ack_end{return corrupt("flushed physical length");}
        if hash_owned_prefix(&mut self.wal,self.m.wal_seed_len)?!=self.m.wal_seed_sha
            || hash_owned_prefix(&mut self.ack,self.m.ack_seed_len)?!=self.m.ack_seed_sha{
            return corrupt("flush generation seed digest");
        }
        let mut digest=Sha256::new();
        digest.update(if self.m.schema.is_some(){b"ARW-REGION-FLUSH-v2\0"}else{b"ARW-REGION-FLUSH-v1\0"});
        digest.update(self.coord.rx.to_le_bytes());digest.update(self.coord.rz.to_le_bytes());
        digest.update(self.m.generation.to_le_bytes());digest.update(seq.to_le_bytes());digest.update(self.m.through.to_le_bytes());
        digest.update(manifest_sha);digest.update(self.m.base_len.to_le_bytes());
        let mut base=File::open(&self.paths.base)?;
        if base.metadata()?.len()!=self.m.base_len{return corrupt("flush base handle length");}
        let mut base_hash=Sha256::new();let mut left=self.m.base_len;let mut buf=[0;65536];
        while left>0{
            let n=left.min(buf.len()as u64)as usize;base.read_exact(&mut buf[..n])?;
            base_hash.update(&buf[..n]);digest.update(&buf[..n]);left-=n as u64;
        }
        let base_sha:Hash=base_hash.finalize().into();
        if base_sha!=self.m.base_sha||base.metadata()?.len()!=self.m.base_len{return corrupt("flush immutable base digest");}
        digest.update(self.wal_end.to_le_bytes());digest.update(self.ack_end.to_le_bytes());
        let wal_header=read_exact_at(&mut self.wal,0,wal_header_len(self.m.schema))?;
        let ack_header_bytes=read_exact_at(&mut self.ack,0,ACK_HEADER)?;
        if wal_header!=bound_header(self.coord,self.m.schema)||ack_header_bytes!=ack_header(self.coord,self.m.generation){
            return corrupt("flush header identity");
        }
        digest.update(&wal_header);digest.update(&ack_header_bytes);
        let checkpoint=usize::from(self.m.through>0);
        let count=self.overlay.ordered_records.len().checked_add(checkpoint).ok_or(WalError::Limit("flush frame count"))?;
        let expected_ack=ACK_HEADER as u64+(count as u64).checked_mul(ACK_LEN as u64).ok_or(WalError::Limit("flush ACK bytes"))?;
        if expected_ack!=self.ack_end||count>MAX_RECORDS{return corrupt("flush ACK count");}
        let mut off=wal_header_len(self.m.schema) as u64;let mut last=self.m.through;
        for i in 0..count{
            let a=read_exact_at(&mut self.ack,ACK_HEADER as u64+i as u64*ACK_LEN as u64,ACK_LEN)?;
            let(s,end,record_sha)=read_receipt(&a)?;
            let n=end.checked_sub(off).ok_or(WalError::Corrupt("flush record bounds"))?;
            if n<REC_OVERHEAD as u64||n>MAX_PAYLOAD as u64+REC_OVERHEAD as u64||end>self.wal_end{
                return corrupt("flush record length");
            }
            let record_bytes=read_exact_at(&mut self.wal,off,n as usize)?;
            if sha(&record_bytes)!=record_sha{return corrupt("flush acknowledged record SHA");}
            let decoded=decode_record(self.coord,&record_bytes)?;
            if decoded.op.requires_schema()&&self.m.schema.is_none(){return corrupt("integer WAL operation without schema binding");}
            if decoded.seq!=s{return corrupt("flush ACK sequence");}
            if checkpoint==1&&i==0{
                if decoded.seq!=self.m.through||decoded.op!=(WalOp::Checkpoint{compacted_through_seq:self.m.through}){
                    return corrupt("flush checkpoint identity");
                }
            }else{
                let expected=self.overlay.ordered_records.get(i-checkpoint).ok_or(WalError::Corrupt("flush ordered record missing"))?;
                if &decoded!=expected||last.checked_add(1)!=Some(s){return corrupt("flush journal postimage mismatch");}
                last=s;
            }
            // The length is part of the digest; raw bytes are from the
            // fsynced handles rather than any re-encoded journal record.
            digest.update(n.to_le_bytes());digest.update(&record_bytes);digest.update(&a);off=end;
        }
        if off!=self.wal_end||last!=seq||self.wal.metadata()?.len()!=self.wal_end||
            self.ack.metadata()?.len()!=self.ack_end{return corrupt("flush physical end/head mismatch");}
        let(current,current_sha)=latest(&self.dir,self.coord)?.ok_or(WalError::MissingManifest)?;
        if current.generation!=self.m.generation||current_sha!=manifest_sha{return corrupt("flush manifest changed during digest");}
        Ok(FlushedRegionCut{region:self.coord,generation:self.m.generation,durable_seq:seq,
            wal_bytes:self.wal_end,ack_bytes:self.ack_end,manifest_sha256:manifest_sha,base_sha256:base_sha,sha256:digest.finalize().into()})
    }
    pub fn begin_compaction(&self)->Option<CompactionPlan>{
        if self.poisoned||self.overlay.pending_edit_count==0{return None;}let mut slot=self.plan.lock().ok()?;if slot.is_some(){return None;}
        let plan=CompactionPlan{generation:self.generation(),snapshot_through_seq:self.last_seq(),base_sha256:self.m.base_sha,overlay:Arc::new(self.overlay.clone())};
        *slot=Some(plan.clone());Some(plan)
    }
    pub fn cancel_compaction(&mut self,through:u64)->Result<()>{self.healthy()?;let mut slot=self.plan.lock().map_err(|_|WalError::Conflict("plan lock"))?;
        if slot.as_ref().is_none_or(|p|p.snapshot_through_seq!=through){return Err(WalError::Conflict("not current plan"));}
        *slot=None;Ok(())
    }
    pub fn commit_compaction(&mut self,base_arw_path:&Path,new_arw_bytes:&[u8],snapshot_through_seq:u64)->Result<CompactionResult>{
        self.healthy()?;
        // Compare logical region name; caller may supply the same path relative
        // to CWD, but parent must canonicalize to the leased directory.
        if base_arw_path.file_name()!=region_arw_path(&self.dir,self.coord).file_name()||
            base_arw_path.parent().filter(|p|!p.as_os_str().is_empty()).unwrap_or(Path::new(".")).canonicalize()?!=self.dir{return Err(WalError::Conflict("wrong logical base path"));}
        let plan=self.plan.lock().map_err(|_|WalError::Conflict("plan lock"))?.clone().ok_or(WalError::Conflict("no plan"))?;
        if plan.generation!=self.generation()||plan.base_sha256!=self.m.base_sha||plan.snapshot_through_seq!=snapshot_through_seq||
            snapshot_through_seq<=self.m.through||snapshot_through_seq>self.last_seq(){return Err(WalError::Conflict("stale snapshot fence"));}
        if new_arw_bytes.is_empty()||new_arw_bytes.len() as u64>MAX_BASE_BYTES{return Err(WalError::Limit("base bytes"));}
        verify_base(&self.paths.base,&self.m)?;self.validator.validate_base_bytes(self.coord,new_arw_bytes)?;
        self.validator.validate_compaction(self.coord,&self.paths.base,&plan,new_arw_bytes)?;
        let g=self.generation().checked_add(1).ok_or(WalError::Limit("generation"))?;if g>=MAX_GENERATIONS{return Err(WalError::Limit("generation retention"));}
        let a=choose_attempt(&self.dir,self.coord,g)?;let p=generation_paths(&self.dir,self.coord,g,a);
        drop(write_new(&p.base,new_arw_bytes)?);self.validator.validate_base_file(self.coord,&p.base)?;
        let mut wal=write_new(&p.wal,&bound_header(self.coord,self.m.schema))?;let mut ack=write_new(&p.ack,&ack_header(self.coord,g))?;
        // Rotated leading checkpoint reuses covered logical S as marker;
        // following live records strictly increase from S+1, no live seq reuse.
        let first=WalRecord{seq:snapshot_through_seq,op:WalOp::Checkpoint{compacted_through_seq:snapshot_through_seq}};
        let mut off=wal_header_len(self.m.schema) as u64;let mut aoff=ACK_HEADER as u64;let mut next=RegionWalOverlay::at(snapshot_through_seq,self.m.schema);
        // All appends are fenced by &mut self and process lease. Prior plan
        // could be built concurrently while S+1... accumulated. Copy exact
        // ordered tail, never use lossy collapsed maps as journal.
        for rec in std::iter::once(&first).chain(self.overlay.ordered_records.iter().filter(|r|r.seq>snapshot_through_seq)){
            if rec.seq!=first.seq{if Some(rec.seq)!=next.last_seq.checked_add(1){return corrupt("compaction tail sequence");}
                validate_transition(self.validator.as_ref(),self.coord,&p.base,&next,&rec.op)?;}
            let b=encode_record(self.coord,rec)?;off=off.checked_add(b.len() as u64).ok_or(WalError::Limit("rotate offset"))?;
            aoff=aoff.checked_add(ACK_LEN as u64).ok_or(WalError::Limit("rotate receipt offset"))?;
            if off>MAX_WAL_BYTES||aoff>ACK_HEADER as u64+MAX_RECORDS as u64*ACK_LEN as u64{return Err(WalError::Limit("rotation size"));}
            wal.write_all(&b)?;ack.write_all(&receipt(rec.seq,off,&b))?;
            if rec.seq!=first.seq{next.apply(rec.clone());}
        }
        if next.last_seq!=self.last_seq(){return corrupt("lost compaction tail");}
        wal.sync_all()?;ack.sync_all()?;
        let m=make_manifest(&self.dir,&p,GenerationIdentity{coord:self.coord,generation:g,attempt:a},snapshot_through_seq,next.last_seq,self.manifest_sha,self.m.schema)?;
        let h=match publish(&self.dir,&m,self.durability.as_ref()){Ok(h)=>h,Err(e)=>{self.poisoned=true;return Err(e);}};
        // Publication durable. Old base/WAL/ACK/manifests remain untouched.
        // No fallible IO after commit point; replace in-memory active handles.
        self.wal=wal;self.ack=ack;self.wal_end=off;self.ack_end=aoff;self.m=m;self.manifest_sha=h;self.paths=p;self.overlay=next;
        *self.plan.get_mut().unwrap_or_else(|e|e.into_inner())=None;
        Ok(CompactionResult{generation:g,compacted_through_seq:snapshot_through_seq,last_seq:self.last_seq(),retained_records:self.overlay.pending_edit_count,
            active_base_path:self.paths.base.clone(),active_wal_path:self.paths.wal.clone()})
    }
}

pub fn open_region_v2(dir:&Path,c:RegionCoord,schema:WalSchemaBinding,validator:Arc<dyn WalValidation>,durability:Arc<dyn DirectorySync>)->WalResult<(RegionWalWriter,WalReplayReport)>{
    RegionWalWriter::open_v2(dir,c,schema,validator,durability)
}

#[cfg(test)]mod tests{
    use super::*;
    #[test]fn negatives(){assert_eq!(RegionCoord::from_chunk(-1,-33),RegionCoord{rx:-1,rz:-2});}
    #[test]fn header_twenty(){assert_eq!(header(RegionCoord{rx:-1,rz:2}).len(),20);}
    #[test]fn crc_standard(){assert_eq!(crc32(b"123456789"),0xcbf43926);}
    #[test]fn region_mismatch(){let c=RegionCoord{rx:0,rz:0};assert!(WalOp::DeleteChunk{cx:-1,cz:0}.validate(c).is_err());}
    #[test]fn block_bounds(){let c=RegionCoord{rx:0,rz:0};assert!(WalOp::SetBlock{cx:0,cz:0,lx:16,y:64,lz:0,block_state:"air".into()}.validate(c).is_err());
        assert!(WalOp::RemoveBlockEntity{cx:0,cz:0,x:16,y:64,z:0}.validate(c).is_err());}
    #[test]fn strict_record(){let c=RegionCoord{rx:0,rz:0};let r=WalRecord{seq:1,op:WalOp::DeleteChunk{cx:0,cz:0}};let mut b=encode_record(c,&r).unwrap();assert_eq!(decode_record(c,&b).unwrap(),r);b.push(0);assert!(decode_record(c,&b).is_err());}
    #[cfg(unix)]mod disk{
        use super::*;use std::sync::atomic::{AtomicU64,Ordering};
        // Synthetic byte fixtures, not valid Minecraft containers or actual
        // durability-power-loss evidence. Real adapter must prove semantics.
        struct Fixture;
        impl WalValidation for Fixture{
            fn validate_base_bytes(&self,_:RegionCoord,b:&[u8])->Result<()>{if b.is_empty(){invalid("fixture base")}else{Ok(())}}
            fn validate_base_file(&self,_:RegionCoord,p:&Path)->Result<()>{if regular(p)?==0{invalid("fixture base")}else{Ok(())}}
            fn validate_op(&self,_:RegionCoord,_:&Path,_:&RegionWalOverlay,_:&WalOp)->Result<()>{Ok(())}
            fn validate_compaction(&self,_:RegionCoord,_:&Path,plan:&CompactionPlan,b:&[u8])->Result<()>{if b==&plan.snapshot_through_seq.to_le_bytes()[..]{Ok(())}else{invalid("fixture compaction witness")}}
        }
        static NEXT:AtomicU64=AtomicU64::new(0);
        struct Temp(PathBuf);impl Temp{fn new()->Self{loop{let p=std::env::temp_dir().join(format!("arw-wal-fixture-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));match fs::create_dir(&p){Ok(())=>return Self(p),Err(e)if e.kind()==io::ErrorKind::AlreadyExists=>continue,Err(e)=>panic!("{e}")}}}}
        impl Drop for Temp{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
        fn c()->RegionCoord{RegionCoord{rx:0,rz:0}}fn create(t:&Temp)->RegionWalWriter{RegionWalWriter::create(&t.0,c(),b"base",Arc::new(Fixture),Arc::new(StdDirectorySync)).unwrap().0}
        fn open(t:&Temp)->Result<(RegionWalWriter,WalReplayReport)>{RegionWalWriter::open(&t.0,c(),Arc::new(Fixture),Arc::new(StdDirectorySync))}
        fn block(x:u8,name:&str)->WalOp{WalOp::SetBlock{cx:0,cz:0,lx:x,y:64,lz:0,block_state:name.into()}}
        #[test]fn append_reload(){let t=Temp::new();let mut w=create(&t);assert_eq!(w.append(block(0,"stone")).unwrap(),1);drop(w);let(w,r)=open(&t).unwrap();assert_eq!(r.last_seq,1);assert_eq!(w.overlay.block_edits[&(0,0)][&(0,64,0)],"stone");}
        #[test]fn batch_last_wins(){let t=Temp::new();let mut w=create(&t);w.append(WalOp::SetBlockBatch{cx:0,cz:0,palette:vec!["a".into(),"b".into()],edits:vec![(0,64,0,0),(0,64,0,1)]}).unwrap();assert_eq!(w.overlay.block_edits[&(0,0)][&(0,64,0)],"b");}
        #[test]fn delete_replace_precedence(){let t=Temp::new();let mut w=create(&t);w.append(block(0,"a")).unwrap();w.append(WalOp::DeleteChunk{cx:0,cz:0}).unwrap();assert!(w.append(block(1,"b")).is_err());w.append(WalOp::ReplaceChunkRaw{cx:0,cz:0,chunk_blob:vec![1]}).unwrap();w.append(block(1,"b")).unwrap();assert!(!w.overlay.deleted_chunks.contains(&(0,0)));assert!(!w.overlay.block_edits[&(0,0)].contains_key(&(0,64,0)));assert_eq!(w.overlay.ordered_records.len(),4);}
        #[test]fn be_and_display_order(){let t=Temp::new();let mut w=create(&t);w.append(WalOp::SetBlockEntity{cx:0,cz:0,x:0,y:64,z:0,id:"be".into(),nbt_bytes:vec![1]}).unwrap();w.append(WalOp::UpsertDisplay{id:[1;16],entity_bytes:vec![2]}).unwrap();w.append(WalOp::ReplaceChunkRaw{cx:0,cz:0,chunk_blob:vec![3]}).unwrap();w.append(WalOp::RemoveDisplay{id:[1;16]}).unwrap();assert!(w.overlay.block_entity_edits.is_empty());assert_eq!(w.overlay.display_edits[&[1;16]],None);drop(w);assert_eq!(open(&t).unwrap().0.overlay.ordered_records.len(),4);}
        fn suffix(w:&mut RegionWalWriter,flip:bool){let mut b=encode_record(c(),&WalRecord{seq:2,op:block(1,"b")}).unwrap();if flip{let n=b.len();b[n-1]^=1;}else{b.truncate(b.len()-2);}w.wal.seek(SeekFrom::End(0)).unwrap();w.wal.write_all(&b).unwrap();w.wal.sync_all().unwrap();}
        #[test]fn torn_unacked(){let t=Temp::new();let mut w=create(&t);w.append(block(0,"a")).unwrap();suffix(&mut w,false);drop(w);let(w,r)=open(&t).unwrap();assert_eq!(r.last_seq,1);assert!(r.corrupt_tail_detected&&r.truncated_tail_bytes>0);assert_eq!(regular(w.active_wal_path()).unwrap(),w.wal_bytes());}
        #[test]fn crc_bad_unacked(){let t=Temp::new();let mut w=create(&t);w.append(block(0,"a")).unwrap();suffix(&mut w,true);drop(w);let(_,r)=open(&t).unwrap();assert_eq!(r.last_seq,1);assert!(r.corrupt_tail_detected);}
        #[test]fn crc_bad_acked_quarantine(){let t=Temp::new();let mut w=create(&t);w.append(block(0,"a")).unwrap();let len=w.wal_end;let byte=read_exact_at(&mut w.wal,len-1,1).unwrap()[0]^1;w.wal.seek(SeekFrom::Start(len-1)).unwrap();w.wal.write_all(&[byte]).unwrap();w.wal.sync_all().unwrap();drop(w);assert!(matches!(open(&t),Err(WalError::Corrupt(_))));assert_eq!(regular(&region_wal_path(&t.0,c())).unwrap(),len);}
        #[test]fn compact_concurrent_tail(){let t=Temp::new();let mut w=create(&t);for n in 0..5{w.append(block(n,"a")).unwrap();}let p=w.begin_compaction().unwrap();assert_eq!(p.snapshot_through_seq,5);w.append(block(5,"b")).unwrap();w.append(block(6,"c")).unwrap();
            let result=w.commit_compaction(&region_arw_path(&t.0,c()),&5u64.to_le_bytes(),5).unwrap();assert_eq!((result.compacted_through_seq,result.last_seq,result.retained_records),(5,7,2));assert_ne!(result.active_base_path,region_arw_path(&t.0,c()));drop(w);let(mut w,r)=open(&t).unwrap();assert_eq!((r.compacted_through_seq,r.last_seq),(5,7));assert_eq!(w.overlay.ordered_records.iter().map(|r|r.seq).collect::<Vec<_>>(),vec![6,7]);assert_eq!(w.append(block(7,"d")).unwrap(),8);}
        #[test]fn stale_plan(){let t=Temp::new();let mut w=create(&t);w.append(block(0,"a")).unwrap();w.begin_compaction().unwrap();assert!(w.commit_compaction(&region_arw_path(&t.0,c()),&2u64.to_le_bytes(),2).is_err());assert_eq!(w.generation(),0);}
        #[test]fn partial_receipt_suffix(){let t=Temp::new();let mut w=create(&t);w.append(block(0,"a")).unwrap();
            let b=encode_record(c(),&WalRecord{seq:2,op:block(1,"b")}).unwrap();let a=receipt(2,w.wal_end+b.len() as u64,&b);
            w.wal.seek(SeekFrom::End(0)).unwrap();w.wal.write_all(&b).unwrap();w.wal.sync_all().unwrap();
            w.ack.seek(SeekFrom::End(0)).unwrap();w.ack.write_all(&a[..11]).unwrap();w.ack.sync_all().unwrap();drop(w);
            let(_,r)=open(&t).unwrap();assert_eq!(r.last_seq,1);assert!(r.truncated_tail_bytes>0&&r.corrupt_tail_detected);}
        #[test]fn two_unack_records_quarantine(){let t=Temp::new();let mut w=create(&t);w.append(block(0,"a")).unwrap();
            for seq in 2..=3{let b=encode_record(c(),&WalRecord{seq,op:block(1,"b")}).unwrap();w.wal.seek(SeekFrom::End(0)).unwrap();w.wal.write_all(&b).unwrap();}
            w.wal.sync_all().unwrap();let len=w.wal.metadata().unwrap().len();drop(w);assert!(matches!(open(&t),Err(WalError::Corrupt(_))));assert_eq!(regular(&region_wal_path(&t.0,c())).unwrap(),len);}
        #[test]fn corrupt_highest_no_rollback(){let t=Temp::new();let mut w=create(&t);w.append(block(0,"a")).unwrap();w.begin_compaction().unwrap();
            w.commit_compaction(&region_arw_path(&t.0,c()),&1u64.to_le_bytes(),1).unwrap();w.append(block(1,"b")).unwrap();drop(w);
            let path=manifest_path(&t.0,c(),1);let mut f=OpenOptions::new().write(true).open(path).unwrap();f.write_all(b"!").unwrap();f.sync_all().unwrap();
            assert!(matches!(open(&t),Err(WalError::Corrupt(_))));}
        #[test]fn unsupported_sync_before_write(){struct Nope;impl DirectorySync for Nope{fn sync_dir(&self,_:&Path)->WalResult<()>{Err(WalError::DurabilityUnavailable("fixture"))}}
            let t=Temp::new();assert!(RegionWalWriter::create(&t.0,c(),b"base",Arc::new(Fixture),Arc::new(Nope)).is_err());
            assert_eq!(fs::read_dir(&t.0).unwrap().count(),0);}
        #[test]fn wrong_region_header(){let t=Temp::new();let mut w=create(&t);w.wal.seek(SeekFrom::Start(12)).unwrap();w.wal.write_all(&1i32.to_le_bytes()).unwrap();w.wal.sync_all().unwrap();drop(w);assert!(matches!(open(&t),Err(WalError::Corrupt(_))));}
    }

    mod verified_validator_and_digest {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};
        use arrow_protocol::nbt::{NbtCompound, NbtTag, encode_named_compound, encode_network_compound};
        use bytes::BytesMut;
        use crate::arw::container::{
            ArwArchiveInput, ArwChunkInput, ArwFlags, ChunkBiomeSectionInput,
            ChunkBlockSectionInput, InternedBlockEntity, ZlibCompressor, build_archive,
        };

        static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
        struct CrossTemp(PathBuf);
        impl CrossTemp {
            fn new() -> Self {
                loop {
                    let p = std::env::temp_dir().join(format!(
                        "arw-wal-verified-{}-{}",
                        std::process::id(),
                        NEXT_DIR.fetch_add(1, Ordering::Relaxed)
                    ));
                    match fs::create_dir(&p) {
                        Ok(()) => return Self(p),
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                        Err(e) => panic!("{e}"),
                    }
                }
            }
        }
        impl Drop for CrossTemp {
            fn drop(&mut self) {
                if let Err(e) = fs::remove_dir_all(&self.0) {
                    eprintln!("wal test cleanup: {e}");
                }
            }
        }
        struct TestDirSync;
        impl DirectorySync for TestDirSync {
            fn sync_dir(&self, dir: &Path) -> WalResult<()> {
                if !fs::symlink_metadata(dir)?.is_dir() {
                    return Err(WalError::Invalid("test dir sync target"));
                }
                Ok(())
            }
        }
        fn test_fingerprint() -> Hash { [0x5A; 32] }
        fn test_biomes() -> BTreeSet<String> {
            BTreeSet::from(["minecraft:plains".into(), "minecraft:desert".into()])
        }
        fn make_validator(nbt: BlockEntityNbtEncoding) -> Arc<ArchiveWalValidator> {
            Arc::new(
                ArchiveWalValidator::new(
                    Arc::new(ZlibCompressor::default()),
                    test_fingerprint(),
                    test_biomes(),
                    nbt,
                    ArchiveMutationProfile::ArwChunkAndDisplayScene,
                )
                .unwrap(),
            )
        }
        fn be_nbt_bytes(
            id: Option<&str>,
            pos: Option<(i32, i32, i32)>,
            extra: Option<(&str, &str)>,
            encoding: BlockEntityNbtEncoding,
        ) -> Vec<u8> {
            let mut c = NbtCompound::new();
            if let Some(id) = id {
                c.insert("id", NbtTag::String(id.to_owned()));
            }
            if let Some((x, y, z)) = pos {
                c.insert("x", NbtTag::Int(x));
                c.insert("y", NbtTag::Int(y));
                c.insert("z", NbtTag::Int(z));
            }
            if let Some((k, v)) = extra {
                c.insert(k, NbtTag::String(v.to_owned()));
            }
            let mut buf = BytesMut::new();
            match encoding {
                BlockEntityNbtEncoding::NamedFull => encode_named_compound("", &c, &mut buf).unwrap(),
                BlockEntityNbtEncoding::NetworkPayload => encode_network_compound(&c, &mut buf).unwrap(),
            }
            buf.to_vec()
        }
        fn make_archive_bytes(
            block_palette: Vec<String>,
            biome_palette: Vec<String>,
            block_entities: Vec<InternedBlockEntity>,
            dense_edits: &[(usize, usize, usize)],
        ) -> Vec<u8> {
            let mut block_sections: Vec<ChunkBlockSectionInput> =
                (0..24).map(|_| ChunkBlockSectionInput::Uniform(0)).collect();
            for &(sec_idx, cell_idx, pal_idx) in dense_edits {
                match &mut block_sections[sec_idx] {
                    ChunkBlockSectionInput::Uniform(prev) => {
                        let mut arr = Box::new([*prev; 4096]);
                        arr[cell_idx] = pal_idx;
                        block_sections[sec_idx] = ChunkBlockSectionInput::Dense(arr);
                    }
                    ChunkBlockSectionInput::Dense(arr) => {
                        arr[cell_idx] = pal_idx;
                    }
                }
            }
            let input = ArwArchiveInput {
                flags: ArwFlags::SHARDED_REGION | ArwFlags::HAS_SOURCE_FINGERPRINT,
                data_version: 5023,
                section_min_y: -4,
                section_count: 24,
                source_fingerprint: test_fingerprint(),
                chunks: vec![ArwChunkInput {
                    cx: 0,
                    cz: 0,
                    block_palette,
                    block_sections,
                    biome_palette,
                    biome_sections: (0..24).map(|_| ChunkBiomeSectionInput::Uniform(0)).collect(),
                    block_entities,
                    light_payload: None,
                    wire_payload: None,
                }],
                display_scene_bytes: None,
            };
            build_archive(&input, &ZlibCompressor::default()).unwrap().0
        }

        #[test]
        fn archive_wal_validator_block_states_and_biomes() {
            let coord = RegionCoord { rx: 0, rz: 0 };
            let v = make_validator(BlockEntityNbtEncoding::NamedFull);
            let canonical_stairs =
                "minecraft:oak_stairs[facing=north,half=bottom,shape=straight,waterlogged=false]";
            let valid = make_archive_bytes(
                vec!["minecraft:air".into(), canonical_stairs.into()],
                vec!["minecraft:plains".into()],
                vec![],
                &[(0, 0, 1)],
            );
            assert!(v.validate_base_bytes(coord, &valid).is_ok());

            let bad_block = make_archive_bytes(
                vec!["minecraft:air".into(), "minecraft:nonexistent_block".into()],
                vec!["minecraft:plains".into()],
                vec![],
                &[(0, 0, 1)],
            );
            assert!(matches!(v.validate_base_bytes(coord, &bad_block), Err(WalError::Invalid(_))));

            let incomplete_props = make_archive_bytes(
                vec!["minecraft:air".into(), "minecraft:oak_stairs[facing=north]".into()],
                vec!["minecraft:plains".into()],
                vec![],
                &[(0, 0, 1)],
            );
            assert!(matches!(
                v.validate_base_bytes(coord, &incomplete_props),
                Err(WalError::Invalid(_))
            ));

            let bad_biome = make_archive_bytes(
                vec!["minecraft:air".into()],
                vec!["minecraft:unregistered_biome".into()],
                vec![],
                &[],
            );
            assert!(matches!(v.validate_base_bytes(coord, &bad_biome), Err(WalError::Invalid(_))));

            let t = CrossTemp::new();
            let (mut w, _) = RegionWalWriter::create(
                &t.0,
                coord,
                &valid,
                v.clone(),
                Arc::new(TestDirSync),
            )
            .unwrap();
            assert_eq!(
                w.append(WalOp::SetBlock {
                    cx: 0,
                    cz: 0,
                    lx: 1,
                    y: 64,
                    lz: 1,
                    block_state: "minecraft:stone".into(),
                })
                .unwrap(),
                1
            );
            assert!(matches!(
                w.append(WalOp::SetBlock {
                    cx: 0,
                    cz: 0,
                    lx: 2,
                    y: 64,
                    lz: 2,
                    block_state: "minecraft:not_a_block".into(),
                }),
                Err(WalError::Invalid(_))
            ));
            assert!(matches!(
                w.append(WalOp::SetBlock {
                    cx: 0,
                    cz: 0,
                    lx: 2,
                    y: 64,
                    lz: 2,
                    block_state: "minecraft:oak_stairs".into(),
                }),
                Err(WalError::Invalid(_))
            ));
            assert!(matches!(
                w.append(WalOp::SetBlockBatch {
                    cx: 0,
                    cz: 0,
                    palette: vec!["minecraft:stone".into()],
                    edits: vec![(3, 64, 3, 0), (3, 64, 3, 0)],
                }),
                Err(WalError::Invalid(_))
            ));
        }

        #[test]
        fn archive_wal_validator_block_entity_nbt() {
            let coord = RegionCoord { rx: 0, rz: 0 };
            let v_named = make_validator(BlockEntityNbtEncoding::NamedFull);
            let good_chest = InternedBlockEntity {
                x: 4,
                y: 64,
                z: 5,
                id: "minecraft:chest".into(),
                nbt_payload: be_nbt_bytes(
                    Some("minecraft:chest"),
                    Some((4, 64, 5)),
                    Some(("CustomName", "\"Vault\"")),
                    BlockEntityNbtEncoding::NamedFull,
                ),
            };
            let base = make_archive_bytes(
                vec!["minecraft:air".into()],
                vec!["minecraft:plains".into()],
                vec![good_chest.clone()],
                &[],
            );
            assert!(v_named.validate_base_bytes(coord, &base).is_ok());

            // Unregistered block entity type rejected.
            let bad_type = InternedBlockEntity {
                id: "minecraft:bogus_block_entity".into(),
                nbt_payload: be_nbt_bytes(
                    Some("minecraft:bogus_block_entity"),
                    Some((4, 64, 5)),
                    None,
                    BlockEntityNbtEncoding::NamedFull,
                ),
                ..good_chest.clone()
            };
            let bad_type_archive = make_archive_bytes(
                vec!["minecraft:air".into()],
                vec!["minecraft:plains".into()],
                vec![bad_type],
                &[],
            );
            assert!(matches!(
                v_named.validate_base_bytes(coord, &bad_type_archive),
                Err(WalError::Invalid(_))
            ));

            // Mismatched NBT coordinates rejected.
            let wrong_coord = InternedBlockEntity {
                nbt_payload: be_nbt_bytes(
                    Some("minecraft:chest"),
                    Some((9, 64, 5)),
                    None,
                    BlockEntityNbtEncoding::NamedFull,
                ),
                ..good_chest.clone()
            };
            let wrong_coord_archive = make_archive_bytes(
                vec!["minecraft:air".into()],
                vec!["minecraft:plains".into()],
                vec![wrong_coord],
                &[],
            );
            assert!(matches!(
                v_named.validate_base_bytes(coord, &wrong_coord_archive),
                Err(WalError::Invalid(_))
            ));

            // Trailing bytes / corrupt NBT rejected.
            let mut trailing_nbt = good_chest.nbt_payload.clone();
            trailing_nbt.push(0xFF);
            let trailing_be = InternedBlockEntity {
                nbt_payload: trailing_nbt,
                ..good_chest.clone()
            };
            let trailing_archive = make_archive_bytes(
                vec!["minecraft:air".into()],
                vec!["minecraft:plains".into()],
                vec![trailing_be],
                &[],
            );
            assert!(matches!(
                v_named.validate_base_bytes(coord, &trailing_archive),
                Err(WalError::Invalid(_))
            ));

            // Valid WAL SetBlockEntity update succeeds; type change and corrupt NBT fail.
            let t = CrossTemp::new();
            let (mut w, _) =
                RegionWalWriter::create(&t.0, coord, &base, v_named.clone(), Arc::new(TestDirSync))
                    .unwrap();
            assert_eq!(
                w.append(WalOp::SetBlockEntity {
                    cx: 0,
                    cz: 0,
                    x: 4,
                    y: 64,
                    z: 5,
                    id: "minecraft:chest".into(),
                    nbt_bytes: be_nbt_bytes(
                        Some("minecraft:chest"),
                        Some((4, 64, 5)),
                        Some(("CustomName", "\"Updated\"")),
                        BlockEntityNbtEncoding::NamedFull,
                    ),
                })
                .unwrap(),
                1
            );
            assert!(matches!(
                w.append(WalOp::SetBlockEntity {
                    cx: 0,
                    cz: 0,
                    x: 4,
                    y: 64,
                    z: 5,
                    id: "minecraft:barrel".into(),
                    nbt_bytes: be_nbt_bytes(
                        Some("minecraft:barrel"),
                        Some((4, 64, 5)),
                        None,
                        BlockEntityNbtEncoding::NamedFull,
                    ),
                }),
                Err(WalError::Invalid(_))
            ));
            assert!(matches!(
                w.append(WalOp::SetBlockEntity {
                    cx: 0,
                    cz: 0,
                    x: 4,
                    y: 64,
                    z: 5,
                    id: "minecraft:chest".into(),
                    nbt_bytes: vec![0x01, 0x02, 0x03],
                }),
                Err(WalError::Invalid(_))
            ));

            // NetworkPayload encoding: payload without id/x/y/z accepted; wrong embedded x rejected.
            let v_net = make_validator(BlockEntityNbtEncoding::NetworkPayload);
            let net_ok = InternedBlockEntity {
                x: 4,
                y: 64,
                z: 5,
                id: "minecraft:chest".into(),
                nbt_payload: be_nbt_bytes(
                    None,
                    None,
                    Some(("CustomName", "\"NetChest\"")),
                    BlockEntityNbtEncoding::NetworkPayload,
                ),
            };
            let net_ok_archive = make_archive_bytes(
                vec!["minecraft:air".into()],
                vec!["minecraft:plains".into()],
                vec![net_ok],
                &[],
            );
            assert!(v_net.validate_base_bytes(coord, &net_ok_archive).is_ok());

            let net_bad = InternedBlockEntity {
                x: 4,
                y: 64,
                z: 5,
                id: "minecraft:chest".into(),
                nbt_payload: be_nbt_bytes(
                    None,
                    Some((8, 64, 5)),
                    None,
                    BlockEntityNbtEncoding::NetworkPayload,
                ),
            };
            let net_bad_archive = make_archive_bytes(
                vec!["minecraft:air".into()],
                vec!["minecraft:plains".into()],
                vec![net_bad],
                &[],
            );
            assert!(matches!(
                v_net.validate_base_bytes(coord, &net_bad_archive),
                Err(WalError::Invalid(_))
            ));
        }

        #[test]
        fn archive_wal_validator_compaction_semantic_match_and_mismatch() {
            let coord = RegionCoord { rx: 0, rz: 0 };
            let v = make_validator(BlockEntityNbtEncoding::NamedFull);
            let base = make_archive_bytes(
                vec!["minecraft:air".into()],
                vec!["minecraft:plains".into()],
                vec![],
                &[],
            );
            let t = CrossTemp::new();
            let (mut w, _) =
                RegionWalWriter::create(&t.0, coord, &base, v.clone(), Arc::new(TestDirSync))
                    .unwrap();
            assert_eq!(
                w.append(WalOp::SetBlock {
                    cx: 0,
                    cz: 0,
                    lx: 1,
                    y: 64,
                    lz: 1,
                    block_state: "minecraft:stone".into(),
                })
                .unwrap(),
                1
            );
            assert_eq!(
                w.append(WalOp::SetBlock {
                    cx: 0,
                    cz: 0,
                    lx: 2,
                    y: 64,
                    lz: 2,
                    block_state: "minecraft:dirt".into(),
                })
                .unwrap(),
                2
            );
            let plan = w.begin_compaction().unwrap();
            let exact_compacted = v
                .build_compaction(coord, w.active_base_path(), &plan)
                .unwrap();
            assert!(v
                .validate_compaction(coord, w.active_base_path(), &plan, &exact_compacted)
                .is_ok());

            // Syntactically valid archive with one wrong block at (2, 64, 2): sand instead of dirt.
            let sec_idx = ((64i32.div_euclid(16)) + 4) as usize;
            let cell_1 = crate::section_block_index(1, 0, 1);
            let cell_2 = crate::section_block_index(2, 0, 2);
            let mismatched = make_archive_bytes(
                vec![
                    "minecraft:air".into(),
                    "minecraft:stone".into(),
                    "minecraft:sand".into(),
                ],
                vec!["minecraft:plains".into()],
                vec![],
                &[(sec_idx, cell_1, 1), (sec_idx, cell_2, 2)],
            );
            assert!(matches!(
                v.validate_compaction(coord, w.active_base_path(), &plan, &mismatched),
                Err(WalError::Corrupt(_))
            ));
            assert!(matches!(
                w.commit_compaction(&region_arw_path(&t.0, coord), &mismatched, 2),
                Err(WalError::Corrupt(_))
            ));
            assert_eq!(w.generation(), 0);

            let committed = w
                .commit_compaction(&region_arw_path(&t.0, coord), &exact_compacted, 2)
                .unwrap();
            assert_eq!((committed.generation, committed.compacted_through_seq, committed.last_seq), (1, 2, 2));
        }

        #[test]
        fn flush_verified_digest_rejects_physical_tampering() {
            let coord = RegionCoord { rx: 0, rz: 0 };
            let v = make_validator(BlockEntityNbtEncoding::NamedFull);
            let base = make_archive_bytes(
                vec!["minecraft:air".into()],
                vec!["minecraft:plains".into()],
                vec![],
                &[],
            );

            // Clean flush produces deterministic verified digest.
            let t0 = CrossTemp::new();
            let (mut w0, _) =
                RegionWalWriter::create(&t0.0, coord, &base, v.clone(), Arc::new(TestDirSync))
                    .unwrap();
            w0.append(WalOp::SetBlock {
                cx: 0,
                cz: 0,
                lx: 0,
                y: 64,
                lz: 0,
                block_state: "minecraft:stone".into(),
            })
            .unwrap();
            let cut_a = w0.flush_verified_digest().unwrap();
            let cut_b = w0.flush_verified_digest().unwrap();
            assert_eq!(cut_a.region(), coord);
            assert_eq!(cut_a.generation(), 0);
            assert_eq!(cut_a.durable_seq(), 1);
            assert_eq!(cut_a.sha256(), cut_b.sha256());
            assert_ne!(cut_a.sha256(), [0; 32]);

            // Case A: tamper active base file byte in place (same length).
            {
                let mut f = OpenOptions::new().read(true).write(true).open(w0.active_base_path()).unwrap();
                let last_off = f.metadata().unwrap().len() - 1;
                let byte = read_exact_at(&mut f, last_off, 1).unwrap()[0] ^ 0x01;
                f.seek(SeekFrom::Start(last_off)).unwrap();
                f.write_all(&[byte]).unwrap();
                f.sync_all().unwrap();
            }
            assert!(matches!(w0.flush_verified_digest(), Err(WalError::Corrupt(_))));
            assert!(w0.is_poisoned());

            // Case B: tamper acknowledged WAL record byte in place.
            let t1 = CrossTemp::new();
            let (mut w1, _) =
                RegionWalWriter::create(&t1.0, coord, &base, v.clone(), Arc::new(TestDirSync))
                    .unwrap();
            w1.append(WalOp::SetBlock {
                cx: 0,
                cz: 0,
                lx: 0,
                y: 64,
                lz: 0,
                block_state: "minecraft:stone".into(),
            })
            .unwrap();
            {
                let mut f = OpenOptions::new().read(true).write(true).open(w1.active_wal_path()).unwrap();
                let off = w1.wal_end - 1;
                let byte = read_exact_at(&mut f, off, 1).unwrap()[0] ^ 0x01;
                f.seek(SeekFrom::Start(off)).unwrap();
                f.write_all(&[byte]).unwrap();
                f.sync_all().unwrap();
            }
            assert!(matches!(w1.flush_verified_digest(), Err(WalError::Corrupt(_))));
            assert!(w1.is_poisoned());

            // Case C: tamper ACK sidecar byte in place.
            let t2 = CrossTemp::new();
            let (mut w2, _) =
                RegionWalWriter::create(&t2.0, coord, &base, v.clone(), Arc::new(TestDirSync))
                    .unwrap();
            w2.append(WalOp::SetBlock {
                cx: 0,
                cz: 0,
                lx: 0,
                y: 64,
                lz: 0,
                block_state: "minecraft:stone".into(),
            })
            .unwrap();
            {
                let ack_path = w2.active_wal_path().with_extension("wal.ack");
                let mut f = OpenOptions::new().read(true).write(true).open(ack_path).unwrap();
                let off = w2.ack_end - 1;
                let byte = read_exact_at(&mut f, off, 1).unwrap()[0] ^ 0x01;
                f.seek(SeekFrom::Start(off)).unwrap();
                f.write_all(&[byte]).unwrap();
                f.sync_all().unwrap();
            }
            assert!(matches!(w2.flush_verified_digest(), Err(WalError::Corrupt(_))));
            assert!(w2.is_poisoned());

            // Case D: tamper generation manifest on disk.
            let t3 = CrossTemp::new();
            let (mut w3, _) =
                RegionWalWriter::create(&t3.0, coord, &base, v, Arc::new(TestDirSync)).unwrap();
            w3.append(WalOp::SetBlock {
                cx: 0,
                cz: 0,
                lx: 0,
                y: 64,
                lz: 0,
                block_state: "minecraft:stone".into(),
            })
            .unwrap();
            {
                let mp = manifest_path(&t3.0, coord, 0);
                let mut bytes = fs::read(&mp).unwrap();
                bytes[0] ^= 0x01;
                fs::write(&mp, bytes).unwrap();
            }
            assert!(matches!(w3.flush_verified_digest(), Err(WalError::Corrupt(_))));
            assert!(w3.is_poisoned());
        }

        #[cfg(not(unix))]
        #[test]
        fn std_directory_sync_windows_fails_closed_before_mutation() {
            let t = CrossTemp::new();
            let coord = RegionCoord { rx: 0, rz: 0 };
            let v = make_validator(BlockEntityNbtEncoding::NamedFull);
            let base = make_archive_bytes(
                vec!["minecraft:air".into()],
                vec!["minecraft:plains".into()],
                vec![],
                &[],
            );
            assert!(matches!(
                RegionWalWriter::create(&t.0, coord, &base, v, Arc::new(StdDirectorySync)),
                Err(WalError::DurabilityUnavailable(_))
            ));
            assert_eq!(fs::read_dir(&t.0).unwrap().count(), 0);
        }
    }
}
