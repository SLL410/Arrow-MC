#![forbid(unsafe_code)]
//! ARWWLD01 index + immutable raw Anvil preservation bundle.
//! Normalized sections/display props alone cannot reconstruct arbitrary
//! chunk/entity/POI NBT, unknown components, compression/header bytes or
//! external .mcc. Lossless export below copies the verified original byte
//! image ONLY for an unchanged, pinned generation. Post-WAL export needs
//! a separate native lossless merge of the complete current world state.
//! Actual DecodedChunk/reverse registries/complete entity NBT adapters and
//! production snapshot/publish leases are not supplied; fail closed.
use std::{
    collections::{BTreeMap,BTreeSet},
    fs::{self,File,OpenOptions},
    io::{self,Read,Write,Seek,SeekFrom},
    path::{Path,PathBuf,Component},
    sync::atomic::{AtomicU64,Ordering},
    time::{SystemTime,UNIX_EPOCH,Instant},
};
use arrow_protocol::nbt::{NbtCompound,NbtTag,encode_named_compound};
use bytes::BytesMut;
use serde::{Serialize,Deserialize};
use sha2::{Sha256,Digest};
use rayon::prelude::*;
use thiserror::Error;
use crate::anvil::{
    DecodedBiomeSection,DecodedBlockSection,DecodedChunk,DisplayPropBillboard,DisplayPropKind,
    ExtractedDisplayProp,load_region_dir,load_entities_dir,
};
use super::{
    container::{ArwArchiveInput,ArwChunkInput,ChunkBlockSectionInput,ChunkBiomeSectionInput,
        ArwFlags,InternedBlockEntity,StreamCompressor,ArchiveBuildStats,encode_archive,ArwReader},
    display_scene::{DisplayScene,DisplaySceneEntity,SceneDisplayKind,live_anchor_chunk},
    wal::{RegionCoord,region_arw_path},
};

pub const DATA_VERSION_26_3:i32=5023;
const FORMAT_VERSION:u16=1;
const SECTOR:u64=4096;
const MAX_FILES:usize=100_000;
const MAX_DIRS:usize=20_000;
const MAX_DEPTH:usize=32;
const MAX_PATH:usize=4096;
const MAX_FILE_BYTES:u64=64*1024*1024*1024;
const MAX_TOTAL_BYTES:u64=8*1024*1024*1024*1024;
const MAX_ARCHIVE_BYTES:u64=1024*1024*1024;
const MAX_MANIFEST_BYTES:u64=64*1024*1024;
const MAX_PACK_INDICES:usize=16*1024*1024;
const MAX_CHUNKS:usize=1_000_000;
const ROOT_MANIFEST:&str="arw-manifest.json";
const GENERATION_MANIFEST:&str="generation.json";
static NONCE:AtomicU64=AtomicU64::new(0);

#[derive(Debug,Error)]
pub enum MigrateError{
    #[error("I/O: {0}")]Io(#[from] io::Error),
    #[error("manifest: {0}")]Json(#[from] serde_json::Error),
    #[error("invalid migration input: {0}")]Invalid(String),
    #[error("ARW or source corruption: {0}")]Corrupt(String),
    #[error("platform durability barrier unavailable: {0}")]DurabilityUnavailable(&'static str),
    #[error("snapshot or publication generation changed")]Stale,
    #[error("existing output or busy writer; no overwrite")]Exists,
    #[error("publication result uncertain; inspect authoritative manifest, do not retry blindly")]PublishUnknown,
    #[error("operation completed, but owned output lock cleanup failed: {0}")]CleanupAfterCompletion(Box<MigrateError>),
    #[error("operation failed: {primary}; owned output lock cleanup also failed: {cleanup}")]
    OperationAndCleanup{primary:Box<MigrateError>,cleanup:Box<MigrateError>},
}
pub type R<T>=Result<T,MigrateError>;
fn invalid(s:impl Into<String>)->MigrateError{MigrateError::Invalid(s.into())}
fn corrupt(s:impl Into<String>)->MigrateError{MigrateError::Corrupt(s.into())}
fn require(ok:bool,s:&'static str)->R<()>{if ok{Ok(())}else{Err(invalid(s))}}
fn sha(b:&[u8])->[u8;32]{Sha256::digest(b).into()}
fn add(a:u64,b:u64)->R<u64>{a.checked_add(b).ok_or_else(||invalid("byte count overflow"))}
fn add_usize(a:usize,b:usize)->R<usize>{a.checked_add(b).ok_or_else(||invalid("count overflow"))}
fn hex(b:&[u8])->String{
    const DIGITS:&[u8;16]=b"0123456789abcdef";
    let mut s=String::new();
    for &v in b{s.push(char::from(DIGITS[usize::from(v>>4)]));s.push(char::from(DIGITS[usize::from(v&15)]));}s
}
fn hash_field(h:&mut Sha256,b:&[u8]){h.update((b.len() as u64).to_le_bytes());h.update(b);}
fn elapsed(start:Instant)->u64{u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)}

#[derive(Clone,Copy,Debug,PartialEq,Eq,Serialize,Deserialize)]
pub enum TopologyMode{Auto{monolithic_max_chunks:usize},ForceMonolithic,ForceSharded}
impl Default for TopologyMode{fn default()->Self{Self::Auto{monolithic_max_chunks:8192}}}
#[derive(Clone,Copy,Debug,PartialEq,Eq,Serialize,Deserialize)]
pub enum StorageProfile{Archival,InstantBoot}
#[derive(Clone,Copy,Debug,PartialEq,Eq,Serialize,Deserialize)]
pub enum TopologyKind{Monolithic,Sharded}
impl TopologyKind{fn name(self)->&'static str{match self{Self::Monolithic=>"monolithic",Self::Sharded=>"sharded"}}}
#[derive(Clone,Debug,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoMigrateConfig{
    pub profile:StorageProfile,pub topology:TopologyMode,pub compression_level:u32,
    pub verify_roundtrip_blocks:bool,pub keep_legacy_anvil:bool,
}
impl Default for AutoMigrateConfig{fn default()->Self{Self{profile:StorageProfile::Archival,topology:TopologyMode::default(),compression_level:6,verify_roundtrip_blocks:true,keep_legacy_anvil:true}}}
fn topology(mode:TopologyMode,n:usize)->R<TopologyKind>{match mode{
    TopologyMode::Auto{monolithic_max_chunks:m}=>{require(m>0&&m<=MAX_CHUNKS,"topology threshold")?;Ok(if n<=m{TopologyKind::Monolithic}else{TopologyKind::Sharded})},
    TopologyMode::ForceMonolithic=>Ok(TopologyKind::Monolithic),TopologyMode::ForceSharded=>Ok(TopologyKind::Sharded),
}}
#[derive(Clone,Debug)]
pub struct MigrationStats{
    pub topology:&'static str,pub chunk_count:usize,pub total_sections:usize,pub unique_sections:usize,
    pub display_count:usize,pub block_entity_count:usize,pub anvil_bytes:u64,pub arw_bytes:u64,
    pub compression_ratio:f64,pub skipped_up_to_date:bool,pub elapsed_ms:u64,
}
#[derive(Clone,Debug)]
pub struct ExportStats{pub chunk_count:usize,pub region_files:usize,pub entity_region_files:usize,pub poi_region_files:usize,pub files_written:usize,pub anvil_bytes:u64,pub elapsed_ms:u64}
#[derive(Clone,Debug,PartialEq,Eq,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawFileRecord{pub relative_path:String,pub bytes:u64,pub sha256:[u8;32],pub mtime_negative:bool,pub mtime_seconds:u64,pub mtime_nanos:u32}
#[derive(Clone,Debug,PartialEq,Eq,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveRecord{pub region:Option<(i32,i32)>,pub relative_path:String,pub bytes:u64,pub sha256:[u8;32],pub chunk_count:usize}
#[derive(Clone,Debug,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationManifest{
    pub format_version:u16,pub generation:String,pub source_generation:String,
    pub source_fingerprint:[u8;32],pub metadata_fingerprint:[u8;32],pub config_fingerprint:[u8;32],pub adapter_revision:[u8;32],
    pub data_version:i32,pub profile:StorageProfile,pub topology:TopologyKind,pub archives:Vec<ArchiveRecord>,
    pub raw_files:Vec<RawFileRecord>,pub raw_dirs:Vec<String>,pub chunk_count:usize,pub total_sections:usize,
    pub unique_sections:usize,pub display_count:usize,pub block_entity_count:usize,pub anvil_bytes:u64,pub arw_bytes:u64,
    pub base_wal_seq:u64,
}
#[derive(Clone,Debug)]
pub struct OpenedGeneration{pub root:PathBuf,pub manifest:MigrationManifest}
impl MigrationManifest{
    fn stats(&self,skip:bool,start:Instant)->MigrationStats{
        MigrationStats{topology:self.topology.name(),chunk_count:self.chunk_count,total_sections:self.total_sections,
            unique_sections:self.unique_sections,display_count:self.display_count,block_entity_count:self.block_entity_count,
            anvil_bytes:self.anvil_bytes,arw_bytes:self.arw_bytes,compression_ratio:if self.arw_bytes==0{0.0}else{self.anvil_bytes as f64/self.arw_bytes as f64},
            skipped_up_to_date:skip,elapsed_ms:elapsed(start)}
    }
}
// arw_bytes includes normalized archives + exact raw source bytes; excludes
// small manifests and filesystem allocation overhead. Never report only the
// normalized stream size as the lossless bundle compression ratio.

fn portable_segment(s:&str)->bool{
    if s.is_empty()||matches!(s,"."|"..")||s.as_bytes().last().is_some_and(|b|matches!(*b,b'.'|b' '))||
        s.chars().any(|c|c.is_control()||matches!(c,'\\'|'/'|':'|'<'|'>'|'"'|'|'|'?'|'*')){return false;}
    let stem=s.split('.').next().unwrap_or("").to_ascii_uppercase();
    !matches!(stem.as_str(),"CON"|"PRN"|"AUX"|"NUL"|"COM1"|"COM2"|"COM3"|"COM4"|"COM5"|"COM6"|"COM7"|"COM8"|"COM9"|"LPT1"|"LPT2"|"LPT3"|"LPT4"|"LPT5"|"LPT6"|"LPT7"|"LPT8"|"LPT9")
}
fn normal_relative(path:&Path)->R<String>{
    let mut parts=Vec::new();for c in path.components(){match c{
        Component::Normal(s)=>{let s=s.to_str().ok_or_else(||invalid("non-UTF8 source path"))?;
            require(portable_segment(s),"unsafe path component")?;parts.push(s);}
        Component::Prefix(_)=>return Err(invalid("drive/UNC path prefix is not an archive member")),
        Component::RootDir=>return Err(invalid("absolute path root is not an archive member")),
        Component::CurDir=>return Err(invalid("current-directory member path is not canonical")),
        Component::ParentDir=>return Err(invalid("parent traversal in archive member path")),
    }}
    require(!parts.is_empty()&&parts.len()<=MAX_DEPTH,"path depth")?;
    let s=parts.join("/");require(s.len()<=MAX_PATH,"path length")?;Ok(s)
}
fn rel_path(s:&str)->R<PathBuf>{
    let p=PathBuf::from(s);require(normal_relative(&p)?==s,"noncanonical relative path")?;Ok(p)
}
fn one_component(s:&str)->bool{!s.is_empty()&&s.len()<=128&&s.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-'||b==b'_')}
fn ordinary(meta:&fs::Metadata)->bool{
    if meta.file_type().is_symlink(){return false;}
    #[cfg(windows)]{use std::os::windows::fs::MetadataExt;if meta.file_attributes()&0x400!=0{return false;}} // reject reparse points
    meta.is_dir()||meta.is_file()
}
fn checked_meta(p:&Path)->R<fs::Metadata>{let m=fs::symlink_metadata(p)?;require(ordinary(&m),"symlink/reparse/special source path")?;Ok(m)}
fn checked_dir(p:&Path)->R<PathBuf>{require(checked_meta(p)?.is_dir(),"directory required")?;Ok(fs::canonicalize(p)?)}
fn checked_join(root:&Path,rel:&str)->R<PathBuf>{
    let p=rel_path(rel)?;let mut out=root.to_path_buf();
    for c in p.components(){out.push(c.as_os_str());checked_meta(&out)?;}
    Ok(out)
}
type FileMtime=(bool,u64,u32);
type CheckedFileHash=(u64,[u8;32],FileMtime);
fn mtime(m:&fs::Metadata)->R<FileMtime>{
    let t=m.modified()?;Ok(match t.duration_since(UNIX_EPOCH){Ok(d)=>(false,d.as_secs(),d.subsec_nanos()),Err(e)=>{let d=e.duration();(true,d.as_secs(),d.subsec_nanos())}})
}
fn same_meta(a:&fs::Metadata,b:&fs::Metadata)->R<bool>{Ok(a.len()==b.len()&&mtime(a)?==mtime(b)?)}
fn exists(p:&Path)->R<bool>{match fs::symlink_metadata(p){Ok(m)=>{require(ordinary(&m),"unsafe existing target")?;Ok(true)},Err(e) if e.kind()==io::ErrorKind::NotFound=>Ok(false),Err(e)=>Err(e.into())}}
fn hash_file(p:&Path,max:u64)->R<CheckedFileHash>{
    let before=checked_meta(p)?;require(before.is_file()&&before.len()<=max,"file size/type limit")?;
    let mut f=File::open(p)?;require(same_meta(&before,&f.metadata()?)?,"file metadata changed before open")?;
    let mut h=Sha256::new();let mut total=0u64;let mut buf=[0u8;64*1024];
    loop{let n=f.read(&mut buf)?;if n==0{break;}total=add(total,n as u64)?;require(total<=max&&total<=before.len(),"file grew while hashing")?;h.update(&buf[..n]);}
    let after=checked_meta(p)?;if total!=before.len()||!same_meta(&before,&after)?||!same_meta(&before,&f.metadata()?)?{return Err(MigrateError::Stale);}
    Ok((total,h.finalize().into(),mtime(&before)?))
}
fn read_bounded(p:&Path,max:u64)->R<Vec<u8>>{
    let before=checked_meta(p)?;require(before.is_file()&&before.len()<=max,"bounded file size")?;
    let mut b=Vec::new();File::open(p)?.take(max.checked_add(1).ok_or_else(||invalid("read cap"))?).read_to_end(&mut b)?;
    if b.len() as u64!=before.len()||!same_meta(&before,&checked_meta(p)?)?{return Err(MigrateError::Stale);}Ok(b)
}
fn write_new(p:&Path,bytes:&[u8])->R<()>{let mut f=OpenOptions::new().write(true).create_new(true).open(p)?;f.write_all(bytes)?;f.sync_all()?;Ok(())}
fn copy_exact(src:&Path,dst:&Path,r:&RawFileRecord)->R<()>{
    let before=checked_meta(src)?;require(before.is_file()&&before.len()==r.bytes&&r.bytes<=MAX_FILE_BYTES,"raw source size")?;
    let mut from=File::open(src)?;let mut to=OpenOptions::new().write(true).create_new(true).open(dst)?;
    let mut h=Sha256::new();let mut count=0u64;let mut buf=[0u8;64*1024];
    loop{let n=from.read(&mut buf)?;if n==0{break;}count=add(count,n as u64)?;require(count<=r.bytes,"raw source changed")?;h.update(&buf[..n]);to.write_all(&buf[..n])?;}
    to.sync_all()?;let digest:[u8;32]=h.finalize().into();
    if count!=r.bytes||digest!=r.sha256||!same_meta(&before,&checked_meta(src)?)?{return Err(MigrateError::Stale);}
    let(n,d,_)=hash_file(dst,MAX_FILE_BYTES)?;if n!=r.bytes||d!=r.sha256{return Err(corrupt("raw copy readback"));}
    Ok(())
}
/// Metadata-only compatibility fingerprint. DO NOT use as publication or
/// skip authority (same size+mtime can contain different bytes).
pub fn compute_anvil_source_fingerprint(dimension_dir:&Path)->R<[u8;32]>{
    let root=checked_dir(dimension_dir)?;let mut entries=Vec::new();
    for dir in ["region","entities"]{let p=root.join(dir);if !exists(&p)?{continue;}require(checked_meta(&p)?.is_dir(),"region directory")?;
        for e in fs::read_dir(&p)?{let e=e?;if e.path().extension().is_some_and(|s|s=="mca"){
            let path=e.path();let rel=normal_relative(path.strip_prefix(&root).map_err(|_|invalid("source prefix"))?)?;
            let m=checked_meta(&path)?;require(m.is_file(),"region file")?;entries.push((rel,m.len(),mtime(&m)?));
            require(entries.len()<=MAX_FILES,"metadata file count")?;
        }}
    }entries.sort_by(|a,b|a.0.cmp(&b.0));let mut h=Sha256::new();h.update(b"ARW-ANVIL-METADATA-1");
    for(rel,len,(neg,sec,nanos))in entries{hash_field(&mut h,rel.as_bytes());h.update(len.to_le_bytes());h.update([u8::from(neg)]);h.update(sec.to_le_bytes());h.update(nanos.to_le_bytes());}
    Ok(h.finalize().into())
}
/// Explicit immutable dimension root, no old Bukkit path guessing.
/// Retain ALL regular files/dirs under it (including POI/.mcc/unknown
/// metadata). Reject symlink/junction/special and ambiguous nested worlds.
/// Native source lease must guarantee no writer/rename/symlink race; std
/// metadata/content rescans alone cannot establish point-in-time consistency.
fn scan_tree(root:&Path)->R<(Vec<RawFileRecord>,Vec<String>)>{scan_tree_bounded(root,MAX_TOTAL_BYTES,MAX_FILE_BYTES)}
fn scan_tree_bounded(root:&Path,max_total:u64,max_member:u64)->R<(Vec<RawFileRecord>,Vec<String>)>{
    require(checked_meta(&root.join("region"))?.is_dir(),"explicit region directory required")?;
    require(!exists(&root.join("dimensions"))?,"dimension root must not be a multi-dimension world root")?;
    let mut stack=vec![root.to_path_buf()];let mut files=Vec::new();let mut dirs=Vec::new();let mut total=0u64;
    while let Some(d)=stack.pop(){
        for entry in fs::read_dir(&d)?{
            let p=entry?.path();let rel=normal_relative(p.strip_prefix(root).map_err(|_|invalid("source prefix"))?)?;
            let m=checked_meta(&p)?;
            if m.is_dir(){require(dirs.len()<MAX_DIRS,"source directory count")?;dirs.push(rel);stack.push(p);}
            else{
                require(files.len()<MAX_FILES,"source file count")?;
                let remaining=max_total.checked_sub(total).ok_or_else(||invalid("source total byte budget"))?;
                let cap=max_member.min(remaining).min(MAX_FILE_BYTES);require(m.len()<=cap,"source member byte budget")?;
                let (bytes,sha256,(mtime_negative,mtime_seconds,mtime_nanos))=hash_file(&p,cap)?;
                total=add(total,bytes)?;require(total<=max_total&&total<=MAX_TOTAL_BYTES,"source total bytes")?;
                files.push(RawFileRecord{relative_path:rel,bytes,sha256,mtime_negative,mtime_seconds,mtime_nanos});
            }
        }
    }
    files.sort_by(|a,b|a.relative_path.cmp(&b.relative_path));dirs.sort();
    // Windows case folding or case-insensitive target must not alias names.
    let mut folded=BTreeSet::new();for s in dirs.iter().chain(files.iter().map(|f|&f.relative_path)){
        require(folded.insert(s.to_lowercase()),"case-colliding source paths")?;
    }Ok((files,dirs))
}
fn content_fingerprint(files:&[RawFileRecord],dirs:&[String])->[u8;32]{
    let mut h=Sha256::new();h.update(b"ARW-ANVIL-CONTENT-1");h.update((dirs.len() as u64).to_le_bytes());
    for d in dirs{hash_field(&mut h,d.as_bytes());}h.update((files.len() as u64).to_le_bytes());
    for f in files{hash_field(&mut h,f.relative_path.as_bytes());h.update(f.bytes.to_le_bytes());h.update(f.sha256);}
    h.finalize().into()
}
fn region_name(s:&str)->Option<(i32,i32)>{
    let s=s.strip_prefix("r.")?.strip_suffix(".mca")?;let(x,z)=s.split_once('.')?;
    let(a,b)=(x.parse::<i32>().ok()?,z.parse::<i32>().ok()?);
    (format!("{a}.{b}")==s).then_some((a,b))
}
fn region_of(cx:i32,cz:i32)->(i32,i32){(cx.div_euclid(32),cz.div_euclid(32))}
fn coord(rx:i32,rz:i32,slot:usize)->R<(i32,i32)>{
    let x=rx.checked_mul(32).and_then(|v|v.checked_add((slot%32) as i32)).ok_or_else(||invalid("chunk x overflow"))?;
    let z=rz.checked_mul(32).and_then(|v|v.checked_add((slot/32) as i32)).ok_or_else(||invalid("chunk z overflow"))?;Ok((x,z))
}
/// Validate full sector table incl overlap and external chunk references;
/// existing loader must additionally prove supported DataVersion, NBT and
/// exact chunk coordinate/palette semantics. No normalization of raw bytes.
fn scan_mca(root:&Path,files:&[RawFileRecord])->R<BTreeSet<(i32,i32)>>{
    let by_path:BTreeMap<_,_>=files.iter().map(|f|(f.relative_path.as_str(),f)).collect();
    let mut terrain=BTreeSet::new();
    for ent in files{
        let Some((kind,name))=ent.relative_path.split_once('/')else{
            if ent.relative_path.ends_with(".mca"){return Err(invalid("ambiguous root-level region"));}continue;
        };
        if !matches!(kind,"region"|"entities"|"poi")||!name.ends_with(".mca"){continue;}
        let(rx,rz)=region_name(name).ok_or_else(||invalid("noncanonical region filename"))?;
        require(ent.bytes>=2*SECTOR&&ent.bytes%SECTOR==0,"invalid MCA sector length")?;
        let p=checked_join(root,&ent.relative_path)?;let mut f=File::open(p)?;let mut header=[0u8;8192];f.read_exact(&mut header)?;
        let mut locations=Vec::new();let sectors=ent.bytes/SECTOR;
        for slot in 0..1024{
            let i=slot*4;let offset=(u64::from(header[i])<<16)|(u64::from(header[i+1])<<8)|u64::from(header[i+2]);let count=u64::from(header[i+3]);
            if offset==0&&count==0{continue;}
            require(offset>=2&&count>0&&offset.checked_add(count).is_some_and(|end|end<=sectors),"region sector bounds")?;
            locations.push((offset,count,slot));
        }
        locations.sort_unstable();let mut last=2u64;
        for(offset,count,slot)in locations{
            require(offset>=last,"overlapping MCA sectors")?;last=offset+count;
            f.seek(SeekFrom::Start(offset*SECTOR))?;let mut b=[0u8;5];f.read_exact(&mut b)?;
            let n=u64::from(u32::from_be_bytes([b[0],b[1],b[2],b[3]]));require(n>=1&&n<=count*SECTOR-4,"chunk payload length")?;
            let codec=b[4]&0x7f;require(matches!(codec,1..=3),"unsupported Anvil compression codec")?;
            let(cx,cz)=coord(rx,rz,slot)?;
            if b[4]&0x80!=0{
                require(n==1,"invalid external MCA payload marker")?;
                let ext=format!("{kind}/c.{cx}.{cz}.mcc");let e=by_path.get(ext.as_str()).ok_or_else(||corrupt("missing external chunk sidecar"))?;
                require(e.bytes>0,"empty external chunk sidecar")?;
            }
            if kind=="region"{require(terrain.insert((cx,cz)),"duplicate terrain chunk")?;require(terrain.len()<=MAX_CHUNKS,"terrain chunk count")?;}
        }
    }Ok(terrain)
}
/// Exact MC non-spanning packing; no value may truncate, no bits straddle.
pub fn try_pack_vanilla_long_array(indices:&[usize],bits:usize)->R<Vec<i64>>{
    require((1..=64).contains(&bits)&&indices.len()<=MAX_PACK_INDICES,"invalid bit width/count")?;
    let per=64/bits;let mask=if bits==64{u64::MAX}else{(1u64<<bits)-1};
    let mut out=vec![0i64;indices.len().div_ceil(per)];
    for(i,&n)in indices.iter().enumerate(){let v=u64::try_from(n).map_err(|_|invalid("palette index overflow"))?;
        require(v<=mask,"palette index exceeds width")?;let shift=(i%per)*bits;out[i/per]=((out[i/per] as u64)|(v<<shift))as i64;
    }Ok(out)
}
/// Compatibility convenience; native use checked form to distinguish empty
/// input from invalid input. For block states callers choose bits>=4,
/// for biomes bits>=1; singleton palette may omit data entirely.
pub fn pack_vanilla_long_array(indices:&[usize],bits:usize)->Vec<i64>{try_pack_vanilla_long_array(indices,bits).unwrap_or_default()}

// Native integration: hold actual producer snapshot and output generation
// lease through all scans, encoding and publication. No mutex against a
// mutable live Paper directory is fabricated from metadata equality.
pub trait SourceSnapshotLease{
    fn root(&self)->&Path;
    fn generation(&self)->&str;
    fn verify(&self)->R<()>;
}
pub struct ProjectedAnvil{
    pub section_min_y:i16,pub section_count:u16,pub chunks:Vec<ArwChunkInput>,
    pub display_scene:DisplayScene,
}
pub trait AnvilMigrationAdapter{
    fn acquire_snapshot<'a>(&'a self,dimension_dir:&Path)->R<Box<dyn SourceSnapshotLease+'a>>;
    /// Map actual block IDs to exact names/properties and original biome
    /// names, complete block entity NBT. Existing ExtractedDisplayProp is
    /// lossy (no UUID/passengers/interaction/unknown NBT); read raw entity
    /// records in immutable root to produce complete DisplayScene, not only
    /// positional projections. Validate source DataVersion/dimension,
    /// external chunks, coordinates, exact registry identity, no omissions.
    fn project(&self,root:&Path,chunks:BTreeMap<(i32,i32),DecodedChunk>,displays:Vec<ExtractedDisplayProp>,cfg:&AutoMigrateConfig)->R<ProjectedAnvil>;
    fn revision(&self)->[u8;32]; // parser/registry/cache/producer compatibility identity
    fn compressor_binding(&self,cfg:&AutoMigrateConfig,compressor:&dyn StreamCompressor)->R<[u8;32]>;
    /// Check caller holds exclusive output/world writer lease; reject active
    /// WAL/new native state or output tree belonging to another dimension.
    /// Must remain true until publication finishes (not a momentary poll).
    fn verify_output_quiesced(&self,out:&Path)->R<()>;
    fn sync_dir(&self,p:&Path)->R<()>{sync_dir_std(p)}
    /// Native Windows adapter required for durable directory synchronization
    /// and atomic replace of existing pointer, never remove+rename.
    fn publish_manifest(&self,out:&Path,tmp:&Path,dest:&Path,expected:Option<[u8;32]>)->R<()>{publish_std(out,tmp,dest,expected)}
}
fn sync_dir_std(p:&Path)->R<()>{
    #[cfg(unix)]{File::open(p)?.sync_all()?;Ok(())}
    #[cfg(not(unix))]{
        checked_dir(p)?;
        Err(MigrateError::DurabilityUnavailable("native directory sync required on this platform"))
    }
}
fn current_hash(p:&Path)->R<Option<[u8;32]>>{if exists(p)?{Ok(Some(sha(&read_bounded(p,MAX_MANIFEST_BYTES)?)))}else{Ok(None)}}
fn publish_std(out:&Path,tmp:&Path,dest:&Path,expected:Option<[u8;32]>)->R<()>{
    require(tmp.parent()==Some(out)&&dest.parent()==Some(out)&&tmp!=dest,"manifest must publish in same directory")?;
    require(checked_meta(tmp)?.is_file(),"staged manifest is not a regular file")?;
    if current_hash(dest)?!=expected{return Err(MigrateError::Stale);}
    #[cfg(unix)]{fs::rename(tmp,dest)?;sync_dir_std(out).map_err(|_|MigrateError::PublishUnknown)}
    #[cfg(not(unix))]{Err(MigrateError::DurabilityUnavailable("native atomic manifest publish required on this platform"))}
}

/// Content-pinned read-only snapshot lease over an explicit dimension directory.
/// Re-verifies exact regular file inventory and SHA-256 content fingerprint on
/// every `verify()` check so any concurrent writer modification aborts with `Stale`.
pub struct PinnedDirectoryLease{
    root:PathBuf,
    generation:String,
    fingerprint:[u8;32],
    files:Vec<RawFileRecord>,
    dirs:Vec<String>,
}
impl PinnedDirectoryLease{
    pub fn acquire(dimension_dir:&Path)->R<Self>{
        let root=checked_dir(dimension_dir)?;
        let(files,dirs)=scan_tree(&root)?;
        let fingerprint=content_fingerprint(&files,&dirs);
        let generation=format!("anvil-{}",&hex(&fingerprint)[..16]);
        Ok(Self{root,generation,fingerprint,files,dirs})
    }
}
impl SourceSnapshotLease for PinnedDirectoryLease{
    fn root(&self)->&Path{&self.root}
    fn generation(&self)->&str{&self.generation}
    fn verify(&self)->R<()>{
        let(files,dirs)=scan_tree(&self.root)?;
        if files!=self.files||dirs!=self.dirs||content_fingerprint(&files,&dirs)!=self.fingerprint{
            return Err(MigrateError::Stale);
        }
        Ok(())
    }
}

fn canonical_block_state_key(state_id:u32)->R<String>{
    let id=i32::try_from(state_id).map_err(|_|invalid("block state id overflow"))?;
    let(name,props)=arrow_protocol::generated::blocks::block_state_info(id)
        .ok_or_else(||invalid("unregistered MC 26.3 block state id"))?;
    let mut out=name.to_owned();
    if !props.is_empty(){
        let sorted:BTreeMap<_,_>=props.iter().copied().collect();
        out.push('[');
        for(i,(k,v))in sorted.into_iter().enumerate(){
            if i!=0{out.push(',');}
            out.push_str(k);out.push('=');out.push_str(v);
        }
        out.push(']');
    }
    Ok(out)
}
fn project_display_prop(prop:ExtractedDisplayProp)->DisplaySceneEntity{
    let billboard=match prop.billboard{
        DisplayPropBillboard::Fixed=>0,
        DisplayPropBillboard::Vertical=>1,
        DisplayPropBillboard::Horizontal=>2,
        DisplayPropBillboard::Center=>3,
    };
    let kind=match prop.kind{
        DisplayPropKind::Block(b)=>SceneDisplayKind::Block{
            block_state:b.block_name,
            properties:b.properties,
        },
        DisplayPropKind::Item(it)=>{
            let display_transform=match it.display_transform.as_str(){
                "thirdperson_lefthand"=>1,
                "thirdperson_righthand"=>2,
                "firstperson_lefthand"=>3,
                "firstperson_righthand"=>4,
                "head"=>5,
                "gui"=>6,
                "ground"=>7,
                "fixed"=>8,
                "on_shelf"=>9,
                _=>0,
            };
            let cmd=it.custom_model_data.unwrap_or_default();
            SceneDisplayKind::Item{
                item_id:it.item_id,
                display_transform,
                count:it.count,
                item_model:it.item_model,
                custom_model_data_floats:cmd.floats,
                custom_model_data_flags:cmd.flags,
                custom_model_data_strings:cmd.strings,
                custom_model_data_colors:cmd.colors,
                dyed_color:it.dyed_color,
                enchant_glint:None,
                custom_data_nbt:None,
                extra_components_nbt:Vec::new(),
            }
        }
        DisplayPropKind::Text(t)=>{
            let mut flags=0u8;
            if t.shadow{flags|=0x01;}
            if t.see_through{flags|=0x02;}
            if t.default_background{flags|=0x04;}
            flags|=match t.alignment.as_str(){
                "left"=>1<<3,
                "right"=>2<<3,
                _=>0,
            };
            SceneDisplayKind::Text{
                text_json:t.text,
                line_width:t.line_width,
                background:t.background,
                text_opacity:t.text_opacity as u8,
                flags,
            }
        }
    };
    DisplaySceneEntity{
        uuid:None,kind,pos:prop.pos,yaw:prop.yaw,pitch:prop.pitch,
        translation:prop.translation,left_rotation:prop.left_rotation,right_rotation:prop.right_rotation,
        scale:prop.scale,view_range:prop.view_range,width:prop.width,height:prop.height,
        shadow_radius:prop.shadow_radius,shadow_strength:prop.shadow_strength,
        glow_color_override:prop.glow_color_override,brightness:prop.brightness,billboard,
        interpolation_duration:prop.interpolation_duration,teleport_duration:prop.teleport_duration,
        tags:Vec::new(),passengers:Vec::new(),extra_nbt:Vec::new(),
    }
}
fn check_no_active_wal_artifacts(dir:&Path)->R<()>{
    if !exists(dir)?{return Ok(());}
    require(checked_meta(dir)?.is_dir(),"expected output directory")?;
    for entry in fs::read_dir(dir)?{
        let entry=entry?;
        let name=entry.file_name().into_string().map_err(|_|invalid("non-UTF8 output member"))?;
        require(!name.ends_with(".arw.wal")&&!name.ends_with(".arw.lock")&&!name.ends_with(".wal.ack"),
            "active WAL artifact present; output is not quiesced")?;
    }
    Ok(())
}

/// Concrete MC 26.3 official-registry Anvil-to-ARW migration adapter.
pub struct OfficialAnvilMigrationAdapter;
impl OfficialAnvilMigrationAdapter{
    pub fn new()->R<Self>{
        require(arrow_protocol::generated::FROM_OFFICIAL_REPORTS,"official MC 26.3 block state reports required")?;
        Ok(Self)
    }
}
impl AnvilMigrationAdapter for OfficialAnvilMigrationAdapter{
    fn acquire_snapshot<'a>(&'a self,dimension_dir:&Path)->R<Box<dyn SourceSnapshotLease+'a>>{
        Ok(Box::new(PinnedDirectoryLease::acquire(dimension_dir)?))
    }
    fn project(&self,_root:&Path,chunks:BTreeMap<(i32,i32),DecodedChunk>,displays:Vec<ExtractedDisplayProp>,_cfg:&AutoMigrateConfig)->R<ProjectedAnvil>{
        require(arrow_protocol::generated::FROM_OFFICIAL_REPORTS,"official MC 26.3 block state reports required")?;
        let mut projected_chunks=Vec::with_capacity(chunks.len());
        let mut all_displays=Vec::with_capacity(displays.len());
        for((cx,cz),chunk)in chunks{
            require(chunk.chunk_x==cx&&chunk.chunk_z==cz,"decoded chunk coordinate mismatch")?;
            let mut block_palette=Vec::new();
            let mut block_ids=BTreeMap::<String,usize>::new();
            let mut block_sections=Vec::with_capacity(crate::types::SECTION_COUNT);
            let mut biome_palette=Vec::new();
            let mut biome_ids=BTreeMap::<String,usize>::new();
            let mut biome_sections=Vec::with_capacity(crate::types::SECTION_COUNT);
            let mut intern_block=|state_id:u32|->R<usize>{
                let key=canonical_block_state_key(state_id)?;
                if let Some(&idx)=block_ids.get(&key){return Ok(idx);}
                let idx=block_palette.len();
                block_ids.insert(key.clone(),idx);
                block_palette.push(key);
                Ok(idx)
            };
            let mut intern_biome=|name:&str|->R<usize>{
                require(!name.is_empty()&&!name.chars().any(char::is_control),"invalid biome identifier")?;
                if let Some(&idx)=biome_ids.get(name){return Ok(idx);}
                let idx=biome_palette.len();
                let owned=name.to_owned();
                biome_ids.insert(owned.clone(),idx);
                biome_palette.push(owned);
                Ok(idx)
            };
            for sec in &chunk.sections{
                let bs=match &sec.blocks{
                    DecodedBlockSection::Uniform(id)=>ChunkBlockSectionInput::Uniform(intern_block(*id)?),
                    DecodedBlockSection::Dense(arr)=>{
                        let mut dense=Box::new([0usize;4096]);
                        for(i,&id)in arr.iter().enumerate(){dense[i]=intern_block(id)?;}
                        let first=dense[0];
                        if dense.iter().all(|&v|v==first){ChunkBlockSectionInput::Uniform(first)}
                        else{ChunkBlockSectionInput::Dense(dense)}
                    }
                };
                block_sections.push(bs);
                let bm=match &sec.biomes{
                    DecodedBiomeSection::Uniform(name)=>ChunkBiomeSectionInput::Uniform(intern_biome(name)?),
                    DecodedBiomeSection::Paletted{palette,indices}=>{
                        let mut mapped=[0usize;64];
                        for(i,&local_idx)in indices.iter().enumerate(){
                            let name=palette.get(usize::from(local_idx)).ok_or_else(||invalid("biome palette index out of range"))?;
                            mapped[i]=intern_biome(name)?;
                        }
                        let first=mapped[0];
                        if mapped.iter().all(|&v|v==first){ChunkBiomeSectionInput::Uniform(first)}
                        else{ChunkBiomeSectionInput::Dense(Box::new(mapped))}
                    }
                };
                biome_sections.push(bm);
            }
            let mut block_entities=Vec::with_capacity(chunk.block_entities.len());
            for be in chunk.block_entities{
                let be_id=arrow_protocol::generated::registries::block_entity_type::by_id(be.block_entity_type)
                    .ok_or_else(||invalid("unregistered block entity type id"))?;
                require(be.local_x<16&&be.local_z<16,"block entity local coordinates")?;
                let x=cx.checked_mul(16).and_then(|v|v.checked_add(i32::from(be.local_x))).ok_or_else(||invalid("block entity x overflow"))?;
                let y=i32::from(be.y);
                let z=cz.checked_mul(16).and_then(|v|v.checked_add(i32::from(be.local_z))).ok_or_else(||invalid("block entity z overflow"))?;
                let mut compound=match be.nbt{
                    Some(NbtTag::Compound(c))=>c,
                    None=>NbtCompound::new(),
                    Some(_)=>return Err(invalid("block entity NBT payload must be a compound")),
                };
                compound.insert("id",NbtTag::String(be_id.to_owned()));
                compound.insert("x",NbtTag::Int(x));
                compound.insert("y",NbtTag::Int(y));
                compound.insert("z",NbtTag::Int(z));
                let mut buf=BytesMut::new();
                encode_named_compound("",&compound,&mut buf).map_err(|e|corrupt(e.to_string()))?;
                block_entities.push(InternedBlockEntity{x,y,z,id:be_id.to_owned(),nbt_payload:buf.to_vec()});
            }
            for prop in chunk.inline_displays{all_displays.push(project_display_prop(prop));}
            projected_chunks.push(ArwChunkInput{
                cx,cz,block_palette,block_sections,biome_palette,biome_sections,
                block_entities,light_payload:None,wire_payload:None,
            });
        }
        for prop in displays{all_displays.push(project_display_prop(prop));}
        Ok(ProjectedAnvil{
            section_min_y:crate::types::MIN_SECTION_Y as i16,
            section_count:crate::types::SECTION_COUNT as u16,
            chunks:projected_chunks,
            display_scene:DisplayScene::from_entities(all_displays),
        })
    }
    fn revision(&self)->[u8;32]{
        let mut h=Sha256::new();
        h.update(b"ARW-OFFICIAL-ANVIL-ADAPTER-v1\0");
        h.update(DATA_VERSION_26_3.to_le_bytes());
        h.update((arrow_protocol::generated::blocks::BLOCK_STATE_COUNT as u64).to_le_bytes());
        h.finalize().into()
    }
    fn compressor_binding(&self,cfg:&AutoMigrateConfig,compressor:&dyn StreamCompressor)->R<[u8;32]>{
        require(cfg.compression_level<=9,"compression level")?;
        let mut h=Sha256::new();
        h.update(b"ARW-COMPRESSOR-BINDING-v1\0");
        h.update([compressor.codec_id() as u8]);
        h.update(cfg.compression_level.to_le_bytes());
        Ok(h.finalize().into())
    }
    fn verify_output_quiesced(&self,out:&Path)->R<()>{
        if !exists(out)?{return Ok(());}
        check_no_active_wal_artifacts(out)?;
        check_no_active_wal_artifacts(&out.join("regions"))?;
        if exists(&out.join(ROOT_MANIFEST))?{
            let(m,_)=parse_manifest(&out.join(ROOT_MANIFEST))?;
            let gen_root=checked_join(out,&format!("generations/{}",m.generation))?;
            check_no_active_wal_artifacts(&gen_root)?;
            check_no_active_wal_artifacts(&gen_root.join("regions"))?;
        }
        Ok(())
    }
}
fn new_nonce(prefix:&str)->R<String>{
    let n=NONCE.try_update(Ordering::Relaxed,Ordering::Relaxed,|n|n.checked_add(1)).map_err(|_|invalid("nonce exhausted"))?;
    let t=SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_|invalid("invalid clock"))?.as_nanos();
    Ok(format!("{prefix}-{}-{t}-{n}",std::process::id()))
}
struct OutputLock{path:PathBuf,marker:Vec<u8>,cleanup_attempted:bool}
impl OutputLock{
    fn acquire(out:&Path)->R<Self>{
        let path=out.join(".arw-migrate.lock");let marker=new_nonce("lock")?.into_bytes();
        match write_new(&path,&marker){
            Ok(())=>Ok(Self{path,marker,cleanup_attempted:false}),
            Err(MigrateError::Io(e)) if e.kind()==io::ErrorKind::AlreadyExists=>Err(MigrateError::Exists),
            Err(e)=>Err(e), // retain a possibly incomplete marker for reconciliation
        }
    }
    fn remove_owned(&self)->R<()>{
        if read_bounded(&self.path,1024)?!=self.marker{return Err(MigrateError::Stale);}
        fs::remove_file(&self.path)?;Ok(())
    }
    fn finish<T>(mut self,result:R<T>)->R<T>{
        self.cleanup_attempted=true;
        match (result,self.remove_owned()){
            (result,Ok(()))=>result,
            (Ok(_),Err(cleanup))=>Err(MigrateError::CleanupAfterCompletion(Box::new(cleanup))),
            (Err(primary),Err(cleanup))=>Err(MigrateError::OperationAndCleanup{
                primary:Box::new(primary),cleanup:Box::new(cleanup)}),
        }
    }
}
impl Drop for OutputLock{
    fn drop(&mut self){
        // Unwind only. Explicit finish reports any normal-path cleanup
        // failure and never removes a marker that no longer matches.
        if !self.cleanup_attempted{
            self.cleanup_attempted=true;
            if let Err(error)=self.remove_owned(){tracing::error!(%error,"ARW output lock retained; reconcile ownership");}
        }
    }
}
fn prepare_output(input:&Path,original:&Path,out:&Path)->R<PathBuf>{
    let root=checked_dir(input)?;let original=checked_dir(original)?;
    // Only create a single new leaf under already-existing, checked parent.
    let parent=checked_dir(out.parent().ok_or_else(||invalid("output parent required"))?)?;
    let name=out.file_name().ok_or_else(||invalid("output name required"))?;let candidate=parent.join(name);
    require(!candidate.starts_with(&root)&&!root.starts_with(&candidate)&&!candidate.starts_with(&original)&&!original.starts_with(&candidate),"source/output overlap")?;
    if !exists(&candidate)?{fs::create_dir(&candidate)?;}
    let actual=checked_dir(&candidate)?;require(!actual.starts_with(&root)&&!root.starts_with(&actual)&&!actual.starts_with(&original)&&!original.starts_with(&actual),"source/output alias")?;Ok(actual)
}
fn mkdir(p:&Path)->R<()>{if exists(p)?{require(checked_meta(p)?.is_dir(),"expected directory")}else{fs::create_dir(p)?;Ok(())}}
fn cfg_fingerprint(cfg:&AutoMigrateConfig,c:&dyn StreamCompressor,a:&dyn AnvilMigrationAdapter)->R<[u8;32]>{
    require(cfg.compression_level<=9,"compression level")?;
    let mut h=Sha256::new();h.update(b"ARW-MIGRATE-CONFIG-1");hash_field(&mut h,&serde_json::to_vec(cfg)?);
    h.update([c.codec_id()as u8]);h.update(a.revision());h.update(a.compressor_binding(cfg,c)?);Ok(h.finalize().into())
}
fn archive_rel(region:Option<(i32,i32)>)->String{match region{None=>"world.arw".into(),Some((rx,rz))=>format!("regions/r.{rx}.{rz}.arw")}}
fn validate_manifest(m:&MigrationManifest)->R<()>{
    require(m.format_version==FORMAT_VERSION&&m.data_version==DATA_VERSION_26_3&&one_component(&m.generation)&&
        !m.source_generation.is_empty()&&m.source_generation.len()<=256&&!m.source_generation.chars().any(char::is_control)&&m.base_wal_seq==0,"manifest version/generation")?;
    require(m.raw_files.len()<=MAX_FILES&&m.raw_dirs.len()<=MAX_DIRS&&m.chunk_count<=MAX_CHUNKS&&!m.archives.is_empty()&&m.archives.len()<=MAX_CHUNKS,"manifest limits")?;
    require(m.raw_dirs.windows(2).all(|w|w[0]<w[1])&&m.raw_files.windows(2).all(|w|w[0].relative_path<w[1].relative_path),"raw manifest ordering/duplicates")?;
    let mut paths=BTreeSet::new();for d in &m.raw_dirs{rel_path(d)?;require(paths.insert(d.to_lowercase()),"duplicate raw directory")?;}
    let mut raw=0;for f in &m.raw_files{
        rel_path(&f.relative_path)?;require(paths.insert(f.relative_path.to_lowercase())&&f.bytes<=MAX_FILE_BYTES&&f.mtime_nanos<1_000_000_000,"duplicate/invalid raw file")?;
        raw=add(raw,f.bytes)?;
    }
    require(raw==m.anvil_bytes&&raw<=MAX_TOTAL_BYTES&&content_fingerprint(&m.raw_files,&m.raw_dirs)==m.source_fingerprint,"raw manifest digest/size")?;
    let mut regions=BTreeSet::new();let mut count=0usize;let mut bytes=raw;
    for a in &m.archives{require(a.relative_path==archive_rel(a.region)&&regions.insert(a.region)&&a.bytes<=MAX_ARCHIVE_BYTES,"archive path/region/size")?;
        count=add_usize(count,a.chunk_count)?;bytes=add(bytes,a.bytes)?;}
    require(count==m.chunk_count&&bytes==m.arw_bytes&&m.unique_sections<=m.total_sections,"manifest totals")?;
    match m.topology{TopologyKind::Monolithic=>require(m.archives.len()==1&&regions.contains(&None),"monolithic archive shape"),
        TopologyKind::Sharded=>require(!regions.contains(&None),"sharded archive shape")}
}
fn parse_manifest(p:&Path)->R<(MigrationManifest,Vec<u8>)>{let b=read_bounded(p,MAX_MANIFEST_BYTES)?;let m=serde_json::from_slice(&b)?;validate_manifest(&m)?;Ok((m,b))}
fn validate_archive_files(root:&Path,m:&MigrationManifest,c:&dyn StreamCompressor)->R<()>{
    let mut chunks=BTreeSet::new();
    for a in &m.archives{
        let path=checked_join(root,&a.relative_path)?;let b=read_bounded(&path,MAX_ARCHIVE_BYTES)?;
        require(b.len()as u64==a.bytes&&sha(&b)==a.sha256,"archive SHA-256/length")?;
        let reader=ArwReader::new(&b,c).map_err(|e|corrupt(e.to_string()))?;let h=reader.header();
        let flag=if a.region.is_some(){ArwFlags::SHARDED_REGION}else{ArwFlags::MONOLITHIC};
        require(h.data_version==DATA_VERSION_26_3&&h.source_fingerprint==m.source_fingerprint&&
            h.flags&ArwFlags::HAS_SOURCE_FINGERPRINT!=0&&h.flags&(ArwFlags::MONOLITHIC|ArwFlags::SHARDED_REGION)==flag&&
            h.chunk_count as usize==a.chunk_count,"archive generation header")?;
        let idx=reader.read_chunk_index().map_err(|e|corrupt(e.to_string()))?;
        require(idx.len()==a.chunk_count,"archive chunk index count")?;
        for(cx,cz)in idx{require(a.region.is_none_or(|r|r==region_of(cx,cz))&&chunks.insert((cx,cz)),"wrong/duplicate archive chunk")?;}
    }
    require(chunks.len()==m.chunk_count,"generation chunk count")
}
pub fn open_current_generation(out_dir:&Path,c:&dyn StreamCompressor)->R<OpenedGeneration>{
    let out=checked_dir(out_dir)?;let(m,bytes)=parse_manifest(&out.join(ROOT_MANIFEST))?;
    let root=checked_join(&out,&format!("generations/{}",m.generation))?;
    require(checked_meta(&root)?.is_dir(),"generation directory")?;
    let(_,inside)=parse_manifest(&root.join(GENERATION_MANIFEST))?;
    require(inside==bytes,"generation and current manifest disagree")?;
    validate_archive_files(&root,&m,c)?;Ok(OpenedGeneration{root,manifest:m})
}
fn verify_raw(root:&Path,m:&MigrationManifest)->R<()>{
    let raw=checked_join(root,"raw")?;
    let(files,dirs)=scan_tree(&raw)?;
    require(dirs==m.raw_dirs&&content_fingerprint(&files,&dirs)==m.source_fingerprint&&files.len()==m.raw_files.len(),"raw bundle changed")?;
    for (a,b) in files.iter().zip(&m.raw_files){require(a.relative_path==b.relative_path&&a.bytes==b.bytes&&a.sha256==b.sha256,"raw file digest mismatch")?;}
    Ok(())
}
fn stage_raw(src:&Path,root:&Path,files:&[RawFileRecord],dirs:&[String],a:&dyn AnvilMigrationAdapter)->R<()>{
    let raw=root.join("raw");fs::create_dir(&raw)?;
    for d in dirs{fs::create_dir(raw.join(rel_path(d)?))?;}
    for r in files{let p=checked_join(src,&r.relative_path)?;copy_exact(&p,&raw.join(rel_path(&r.relative_path)?),r)?;}
    // Sync children before parent. Native platform adapter owns durability.
    for d in dirs.iter().rev(){a.sync_dir(&raw.join(rel_path(d)?))?;}a.sync_dir(&raw)
}
fn block_id(s:&ChunkBlockSectionInput,i:usize)->usize{match s{ChunkBlockSectionInput::Uniform(v)=>*v,ChunkBlockSectionInput::Dense(v)=>v[i]}}
fn biome_id(s:&ChunkBiomeSectionInput,i:usize)->usize{match s{ChunkBiomeSectionInput::Uniform(v)=>*v,ChunkBiomeSectionInput::Dense(v)=>v[i]}}
fn equal_chunk(a:&ArwChunkInput,b:&ArwChunkInput)->bool{
    if (a.cx,a.cz)!=(b.cx,b.cz)||a.block_sections.len()!=b.block_sections.len()||a.biome_sections.len()!=b.biome_sections.len()||
        a.block_entities.len()!=b.block_entities.len()||a.light_payload!=b.light_payload||a.wire_payload!=b.wire_payload{return false;}
    for(s,t)in a.block_sections.iter().zip(&b.block_sections){for i in 0..4096{
        let x=a.block_palette.get(block_id(s,i));let y=b.block_palette.get(block_id(t,i));if x.is_none()||x!=y{return false;}
    }}
    for(s,t)in a.biome_sections.iter().zip(&b.biome_sections){for i in 0..64{
        let x=a.biome_palette.get(biome_id(s,i));let y=b.biome_palette.get(biome_id(t,i));if x.is_none()||x!=y{return false;}
    }}
    // Container may reorder block entities; compare canonical position/id
    // plus exact opaque payload, never reconstruct from visible ID alone.
    let mut x:Vec<_>=a.block_entities.iter().map(|e|(e.x,e.y,e.z,e.id.as_str(),e.nbt_payload.as_slice())).collect();
    let mut y:Vec<_>=b.block_entities.iter().map(|e|(e.x,e.y,e.z,e.id.as_str(),e.nbt_payload.as_slice())).collect();
    x.sort_unstable();y.sort_unstable();x==y
}
fn verify_normalized(input:&ArwArchiveInput,b:&[u8],c:&dyn StreamCompressor,verify:bool)->R<()>{
    let r=ArwReader::new(b,c).map_err(|e|corrupt(e.to_string()))?;
    let decoded=r.read_full_archive().map_err(|e|corrupt(e.to_string()))?;
    let out=decoded.into_input().map_err(|e|corrupt(e.to_string()))?;
    require(out.source_fingerprint==input.source_fingerprint&&out.data_version==input.data_version&&
        out.section_min_y==input.section_min_y&&out.section_count==input.section_count&&out.chunks.len()==input.chunks.len()&&
        out.display_scene_bytes==input.display_scene_bytes,"normalized archive roundtrip metadata")?;
    if verify{
        let by:BTreeMap<_,_>=out.chunks.iter().map(|x|((x.cx,x.cz),x)).collect();
        require(by.len()==out.chunks.len(),"duplicate decoded chunks")?;
        for x in &input.chunks{require(by.get(&(x.cx,x.cz)).is_some_and(|y|equal_chunk(x,y)),"block/biome/NBT/cache roundtrip mismatch")?;}
    }Ok(())
}
fn scene_bytes(scene:&DisplayScene)->R<Option<Vec<u8>>>{if scene.total_entity_count()==0{Ok(None)}else{
    let bytes=scene.encode().map_err(|e|corrupt(e.to_string()))?;
    let decoded=DisplayScene::decode(&bytes).map_err(|e|corrupt(e.to_string()))?;
    require(decoded.total_entity_count()==scene.total_entity_count(),"display scene roundtrip count")?;Ok(Some(bytes))
}}
fn partition_scene(scene:DisplayScene)->R<BTreeMap<(i32,i32),Vec<DisplaySceneEntity>>>{
    let mut groups:BTreeMap<_,Vec<_>>=BTreeMap::new();
    for(chunk,roots)in scene.chunk_buckets{for e in roots{
        require(live_anchor_chunk(&e)==Some(chunk),"invalid or wrong display anchor")?;
        groups.entry(region_of(chunk.0,chunk.1)).or_default().push(e);
    }}
    for macro_record in scene.macro_displays{
        let anchor=live_anchor_chunk(&macro_record.entity).ok_or_else(||invalid("unplaceable macro display: use archival monolith"))?;
        require(anchor==macro_record.anchor_chunk,"macro anchor mismatch")?;
        groups.entry(region_of(anchor.0,anchor.1)).or_default().push(macro_record.entity);
    }Ok(groups)
}
fn archive_input(flags:u16,p:StorageProfile,min:i16,n:u16,fingerprint:[u8;32],mut chunks:Vec<ArwChunkInput>,scene:Option<Vec<u8>>)->R<ArwArchiveInput>{
    require(n>0,"section count")?;
    chunks.sort_by_key(|c|(c.cx,c.cz));require(chunks.windows(2).all(|w|(w[0].cx,w[0].cz)!=(w[1].cx,w[1].cz)),"duplicate input chunk")?;
    for c in &mut chunks{
        require(c.block_sections.len()==usize::from(n)&&c.biome_sections.len()==usize::from(n),"section count mismatch")?;
        match p{StorageProfile::Archival=>{c.light_payload=None;c.wire_payload=None;},StorageProfile::InstantBoot=>{
            require(c.light_payload.is_some()&&c.wire_payload.is_some(),"InstantBoot cache unavailable")?;
        }}
    }
    Ok(ArwArchiveInput{flags:flags|ArwFlags::HAS_SOURCE_FINGERPRINT,data_version:DATA_VERSION_26_3,
        section_min_y:min,section_count:n,source_fingerprint:fingerprint,chunks,display_scene_bytes:scene})
}
fn write_archive(root:&Path,region:Option<(i32,i32)>,input:ArwArchiveInput,c:&dyn StreamCompressor,verify:bool)->R<(ArchiveRecord,ArchiveBuildStats)>{
    let rel=archive_rel(region);
    let p=match region{None=>root.join(&rel),Some((rx,rz))=>region_arw_path(&root.join("regions"),RegionCoord{rx,rz})};
    require(p==root.join(&rel),"WAL canonical region path mismatch")?;
    let(b,s)=encode_archive(&input,c).map_err(|e|corrupt(e.to_string()))?;
    require(b.len()as u64<=MAX_ARCHIVE_BYTES,"ARW archive size cap")?;
    verify_normalized(&input,&b,c,verify)?;write_new(&p,&b)?;
    let(n,d,_)=hash_file(&p,MAX_ARCHIVE_BYTES)?;require(n==b.len()as u64&&d==sha(&b),"archive readback digest")?;
    Ok((ArchiveRecord{region,relative_path:rel,bytes:n,sha256:d,chunk_count:input.chunks.len()},s))
}
fn build_archives(root:&Path,p:ProjectedAnvil,cfg:&AutoMigrateConfig,kind:TopologyKind,fingerprint:[u8;32],c:&dyn StreamCompressor)->R<Vec<(ArchiveRecord,ArchiveBuildStats)>>{
    let ProjectedAnvil{section_min_y:min,section_count:n,chunks,display_scene}=p;
    match kind{
        TopologyKind::Monolithic=>{let scene=scene_bytes(&display_scene)?;let i=archive_input(ArwFlags::MONOLITHIC,cfg.profile,min,n,fingerprint,chunks,scene)?;Ok(vec![write_archive(root,None,i,c,cfg.verify_roundtrip_blocks)?])}
        TopologyKind::Sharded=>{
            fs::create_dir(root.join("regions"))?;
            let mut by:BTreeMap<_,Vec<_>>=BTreeMap::new();for x in chunks{by.entry(region_of(x.cx,x.cz)).or_default().push(x);}
            let count=display_scene.total_entity_count();let mut scenes=partition_scene(display_scene)?;
            for &region in scenes.keys(){by.entry(region).or_default();}
            require(!by.is_empty(),"empty sharded world")?;
            let mut observed=0usize;let mut jobs=Vec::new();
            for(region,items)in by{
                let scene=DisplayScene::from_entities(scenes.remove(&region).unwrap_or_default());
                observed=add_usize(observed,scene.total_entity_count())?;
                let i=archive_input(ArwFlags::SHARDED_REGION,cfg.profile,min,n,fingerprint,items,scene_bytes(&scene)?)?;
                jobs.push((region,i));
            }
            require(observed==count&&scenes.is_empty(),"sharded display partition incomplete")?;
            // Bounded batch width avoids allocating all encoded shards at once.
            let mut out=Vec::new();let mut jobs=jobs.into_iter();
            let width=rayon::current_num_threads().clamp(1,4);
            loop{let batch:Vec<_>=jobs.by_ref().take(width).collect();if batch.is_empty(){break;}
                let built:Vec<_>=batch.into_par_iter().map(|(r,i)|write_archive(root,Some(r),i,c,cfg.verify_roundtrip_blocks)).collect();
                for result in built{out.push(result?);}
            }Ok(out)
        }
    }
}
/// Migrates a quiesced Anvil dimension directory using the official MC 26.3
/// projection adapter and content-pinned directory lease.
pub fn auto_migrate_dimension(dimension_dir:&Path,arw_out_dir:&Path,cfg:&AutoMigrateConfig,compressor:&dyn StreamCompressor)->R<MigrationStats>{
    let adapter=OfficialAnvilMigrationAdapter::new()?;
    auto_migrate_dimension_with_adapter(dimension_dir,arw_out_dir,cfg,compressor,&adapter)
}
pub fn auto_migrate_dimension_with_adapter(
    dimension_dir:&Path,arw_out_dir:&Path,cfg:&AutoMigrateConfig,c:&dyn StreamCompressor,a:&dyn AnvilMigrationAdapter,
)->R<MigrationStats>{
    let start=Instant::now();let lease=a.acquire_snapshot(dimension_dir)?;lease.verify()?;
    let src=checked_dir(lease.root())?;let original=checked_dir(dimension_dir)?;
    let source_generation=lease.generation().to_owned();
    require(!source_generation.is_empty()&&source_generation.len()<=256&&!source_generation.chars().any(char::is_control),"source generation identity")?;
    a.verify_output_quiesced(arw_out_dir)?; // native lease covers even not-yet-created target
    // Test the actual native barrier before creating/reading any large
    // destination generation, not after staging potentially terabytes.
    let output_parent=checked_dir(arw_out_dir.parent().ok_or_else(||invalid("output parent required"))?)?;
    a.sync_dir(&output_parent)?;
    let out=prepare_output(&src,&original,arw_out_dir)?;
    require(!out.starts_with(&original)&&!original.starts_with(&out),"output overlaps original dimension")?;
    a.verify_output_quiesced(&out)?;let lock=OutputLock::acquire(&out)?;
    let result=(||{
    let config_fingerprint=cfg_fingerprint(cfg,c,a)?;let metadata_fingerprint=compute_anvil_source_fingerprint(&src)?;
    let(files,dirs)=scan_tree(&src)?;let fingerprint=content_fingerprint(&files,&dirs);let expected_chunks=scan_mca(&src,&files)?;lease.verify()?;
    let pointer=out.join(ROOT_MANIFEST);let prior=current_hash(&pointer)?;
    if prior.is_some(){
        // A different existing codec may require native old decoder;
        // do not overwrite a generation we cannot verify.
        let existing=open_current_generation(&out,c)?;
        if existing.manifest.source_fingerprint==fingerprint&&existing.manifest.config_fingerprint==config_fingerprint&&
            existing.manifest.adapter_revision==a.revision(){
            verify_raw(&existing.root,&existing.manifest)?;
            let(now_files,now_dirs)=scan_tree(&src)?;if now_files!=files||now_dirs!=dirs{return Err(MigrateError::Stale);}
            lease.verify()?;if lease.generation()!=source_generation{return Err(MigrateError::Stale);}a.verify_output_quiesced(&out)?;return Ok(existing.manifest.stats(true,start));
        }
    }else{
        // Do not silently replace/adopt legacy separately-written output.
        require(!exists(&out.join("world.arw"))?&&!exists(&out.join("regions"))?,"legacy unmanifested ARW requires explicit import")?;
    }
    let generations=out.join("generations");mkdir(&generations)?;
    let generation=new_nonce(&format!("g-{}",&hex(&fingerprint)[..16]))?;
    let root=generations.join(&generation);fs::create_dir(&root)?;
    // Crash/unwind leaves unpublished immutable attempt, never deletes
    // original .mca/.mcc or old generation. Explicit GC may handle later.
    stage_raw(&src,&root,&files,&dirs,a)?;
    let raw=root.join("raw");let region_dir=raw.join("region");let entities_dir=raw.join("entities");
    let has_entities=exists(&entities_dir)?;
    let(chunks,displays)=rayon::join(||load_region_dir(&region_dir),||if has_entities{load_entities_dir(&entities_dir)}else{Ok(Vec::new())});
    let chunks:BTreeMap<_,_>=chunks.map_err(|e|corrupt(e.to_string()))?.into_iter().collect();let displays=displays.map_err(|e|corrupt(e.to_string()))?;
    require(chunks.keys().copied().collect::<BTreeSet<_>>()==expected_chunks,"Anvil loader omitted/changed terrain coordinates")?;
    let p=a.project(&raw,chunks,displays,cfg)?;
    let coords:BTreeSet<_>=p.chunks.iter().map(|x|(x.cx,x.cz)).collect();
    require(coords.len()==p.chunks.len()&&coords==expected_chunks,"native projection terrain coverage mismatch")?;
    let chunk_count=p.chunks.len();let kind=topology(cfg.topology,chunk_count)?;
    let display_count=p.display_scene.total_entity_count();let mut block_entity_count=0usize;
    for x in &p.chunks{block_entity_count=add_usize(block_entity_count,x.block_entities.len())?;}
    let built=build_archives(&root,p,cfg,kind,fingerprint,c)?;
    let(mut total_sections,mut unique_sections)=(0usize,0usize);let mut archives=Vec::new();let mut anvil_bytes=0u64;
    for f in &files{anvil_bytes=add(anvil_bytes,f.bytes)?;}let mut arw_bytes=anvil_bytes;
    for(rec,s)in built{total_sections=add_usize(total_sections,s.total_sections)?;unique_sections=add_usize(unique_sections,s.unique_sections)?;arw_bytes=add(arw_bytes,rec.bytes)?;archives.push(rec);}
    archives.sort_by(|x,y|x.relative_path.cmp(&y.relative_path));
    let m=MigrationManifest{format_version:FORMAT_VERSION,generation,source_generation:source_generation.clone(),
        source_fingerprint:fingerprint,metadata_fingerprint,config_fingerprint,adapter_revision:a.revision(),data_version:DATA_VERSION_26_3,
        profile:cfg.profile,topology:kind,archives,raw_files:files,raw_dirs:dirs,chunk_count,total_sections,unique_sections,
        display_count,block_entity_count,anvil_bytes,arw_bytes,base_wal_seq:0};
    validate_manifest(&m)?;verify_raw(&root,&m)?;validate_archive_files(&root,&m,c)?;
    let(now_files,now_dirs)=scan_tree(&src)?;if now_files!=m.raw_files||now_dirs!=m.raw_dirs{return Err(MigrateError::Stale);}lease.verify()?;
    a.verify_output_quiesced(&out)?;
    let bytes=serde_json::to_vec(&m)?;require(bytes.len()as u64<=MAX_MANIFEST_BYTES,"manifest size")?;
    write_new(&root.join(GENERATION_MANIFEST),&bytes)?;
    if kind==TopologyKind::Sharded{a.sync_dir(&root.join("regions"))?;}a.sync_dir(&root)?;a.sync_dir(&generations)?;
    let tmp=out.join(new_nonce(".arw-manifest-tmp")?);write_new(&tmp,&bytes)?;
    a.verify_output_quiesced(&out)?;lease.verify()?;if lease.generation()!=source_generation{return Err(MigrateError::Stale);}
    if let Err(e)=a.publish_manifest(&out,&tmp,&pointer,prior){
        return match current_hash(&pointer){Ok(v) if v==prior=>Err(e),_=>Err(MigrateError::PublishUnknown)};
    }
    let opened=open_current_generation(&out,c).map_err(|_|MigrateError::PublishUnknown)?;
    if opened.manifest.generation!=m.generation{return Err(MigrateError::PublishUnknown);}
    // keep_legacy_anvil=false is deliberately NOT deletion authorization.
    Ok(m.stats(false,start))
    })();
    lock.finish(result)
}

// Export original immutable source bytes. NO synthesized normalized NBT
// reconstruction: it would lose unmodeled block/entity/POI/unknown state.
pub trait ArchiveExportGuard{
    /// Must pin exact immutable generation and hold exclusive destination
    /// writer/path ownership through publish (no uncooperative rename race).
    /// Prove no effective edits
    /// (WAL, pending native changes, compaction or state replacements).
    /// If edited, require separate lossless merge/export of complete state.
    fn verify_unmodified(&self,root:&Path,manifest:&MigrationManifest)->R<()>;
    fn sync_dir(&self,p:&Path)->R<()>{sync_dir_std(p)}
    fn publish_new_dimension(&self,staging:&Path,dest:&Path)->R<()>{
        require(staging!=dest&&staging.parent()==dest.parent(),"export publish requires distinct siblings")?;
        checked_dir(staging)?;
        if exists(dest)?{return Err(MigrateError::Exists);}
        #[cfg(unix)]{fs::rename(staging,dest)?;sync_dir_std(dest.parent().ok_or_else(||invalid("export parent"))?).map_err(|_|MigrateError::PublishUnknown)}
        #[cfg(not(unix))]{Err(MigrateError::DurabilityUnavailable("native durable export publish required on this platform"))}
    }
}
/// Concrete guard verifying that an archived generation has `base_wal_seq == 0`,
/// an unmodified immutable directory layout, and byte-exact preserved raw files.
pub struct ImmutableExportGuard;
impl ImmutableExportGuard{
    pub fn new()->Self{Self}
}
impl Default for ImmutableExportGuard{
    fn default()->Self{Self::new()}
}
impl ArchiveExportGuard for ImmutableExportGuard{
    fn verify_unmodified(&self,root:&Path,manifest:&MigrationManifest)->R<()>{
        require(manifest.base_wal_seq==0,"post-WAL generation cannot use unmodified raw export")?;
        generation_immutable_layout(root,manifest)?;
        verify_raw(root,manifest)
    }
}
fn open_export_source(arw_source:&Path,c:&dyn StreamCompressor)->R<OpenedGeneration>{
    let meta=checked_meta(arw_source)?;
    let root=if meta.is_file(){
        require(arw_source.file_name().is_some_and(|n|n=="world.arw"),"standalone archive has no complete raw bundle")?;
        checked_dir(arw_source.parent().ok_or_else(||invalid("archive parent"))?)?
    }else{checked_dir(arw_source)?};
    if exists(&root.join(ROOT_MANIFEST))?{return open_current_generation(&root,c);}
    let root=if root.file_name().is_some_and(|n|n=="regions"){
        checked_dir(root.parent().ok_or_else(||invalid("regions parent"))?)?
    }else{root};
    let(m,_)=parse_manifest(&root.join(GENERATION_MANIFEST))?;
    require(root.file_name().and_then(|s|s.to_str())==Some(m.generation.as_str()),"generation folder identity")?;
    validate_archive_files(&root,&m,c)?;Ok(OpenedGeneration{root,manifest:m})
}
fn generation_immutable_layout(root:&Path,m:&MigrationManifest)->R<()>{
    let mut allowed=BTreeSet::from(["raw".to_owned(),GENERATION_MANIFEST.to_owned()]);
    if m.topology==TopologyKind::Monolithic{allowed.insert("world.arw".into());}
    else{allowed.insert("regions".into());}
    for e in fs::read_dir(root)?{let e=e?;let n=e.file_name().into_string().map_err(|_|invalid("generation path"))?;
        require(allowed.remove(&n),"unexpected generation artifact (possible WAL/compaction)")?;}
    require(allowed.is_empty(),"incomplete generation layout")?;
    if m.topology==TopologyKind::Sharded{
        let mut expected:BTreeSet<_>=m.archives.iter().map(|a|a.relative_path.clone()).collect();
        for e in fs::read_dir(root.join("regions"))?{let e=e?;let name=e.file_name().into_string().map_err(|_|invalid("region name"))?;
            require(expected.remove(&format!("regions/{name}")),"unexpected region WAL/manifest/artifact")?;}
        require(expected.is_empty(),"missing region archive")?;
    }Ok(())
}

/// Read-only observed inventory of one saved migration generation. This is
/// intentionally NOT a native live-world lease or permission to publish.
/// The audit checks exact manifest bytes, raw files and archive hashes both
/// before and after observation; it cannot exclude an uncooperative writer.
pub struct GenerationAuditView{
    out:PathBuf,root:PathBuf,manifest:MigrationManifest,manifest_bytes:Vec<u8>,
    max_raw_bytes:u64,max_member_bytes:u64,max_archive_bytes:u64,
}
impl GenerationAuditView{
    pub fn manifest(&self)->&MigrationManifest{&self.manifest}
    pub fn manifest_sha256(&self)->[u8;32]{sha(&self.manifest_bytes)}
    pub fn manifest_byte_len(&self)->u64{self.manifest_bytes.len()as u64}
    fn verify_manifest(&self)->R<()>{
        let(_,outer)=parse_manifest(&self.out.join(ROOT_MANIFEST))?;
        let(_,inside)=parse_manifest(&self.root.join(GENERATION_MANIFEST))?;
        if outer!=self.manifest_bytes||inside!=self.manifest_bytes{return Err(MigrateError::Stale);}
        generation_immutable_layout(&self.root,&self.manifest)
    }
    fn verify_raw_bytes(&self)->R<()>{
        let raw=checked_join(&self.root,"raw")?;
        let(files,dirs)=scan_tree_bounded(&raw,self.max_raw_bytes,self.max_member_bytes)?;
        require(dirs==self.manifest.raw_dirs&&files.len()==self.manifest.raw_files.len()
            &&content_fingerprint(&files,&dirs)==self.manifest.source_fingerprint,"audited raw inventory mismatch")?;
        for(a,b)in files.iter().zip(&self.manifest.raw_files){
            require(a.relative_path==b.relative_path&&a.bytes==b.bytes&&a.sha256==b.sha256,"audited raw file mismatch")?;
        }Ok(())
    }
    /// Read and fully decode exactly the archive identified by the actual
    /// manifest, with the caller's byte bound checked before allocation.
    pub fn read_archive(&self,index:usize,c:&dyn StreamCompressor)->R<super::container::DecodedArwArchive>{
        let a=self.manifest.archives.get(index).ok_or_else(||invalid("audit archive index"))?;
        require(a.bytes<=self.max_archive_bytes,"audit archive byte limit")?;
        let path=checked_join(&self.root,&a.relative_path)?;
        let bytes=read_bounded(&path,a.bytes)?;
        require(bytes.len()as u64==a.bytes&&sha(&bytes)==a.sha256,"audited archive SHA/length")?;
        let reader=ArwReader::new(&bytes,c).map_err(|e|corrupt(e.to_string()))?;
        let h=reader.header();let flag=if a.region.is_some(){ArwFlags::SHARDED_REGION}else{ArwFlags::MONOLITHIC};
        require(h.data_version==self.manifest.data_version&&h.source_fingerprint==self.manifest.source_fingerprint
            &&h.flags&ArwFlags::HAS_SOURCE_FINGERPRINT!=0&&h.flags&(ArwFlags::MONOLITHIC|ArwFlags::SHARDED_REGION)==flag
            &&h.chunk_count as usize==a.chunk_count,"audited archive generation identity")?;
        let data=reader.read_full_archive().map_err(|e|corrupt(e.to_string()))?;
        require(data.terrain.chunks.len()==a.chunk_count&&data.terrain.chunks.iter().all(|ch|
            a.region.is_none_or(|r|r==region_of(ch.cx,ch.cz))),"audited region coverage")?;
        Ok(data)
    }
    /// Check the complete persisted inventory again after observation. No
    /// filesystem mutation, lock-file creation, or live-state assertion.
    pub fn verify_unchanged(&self)->R<()>{
        self.verify_manifest()?;self.verify_raw_bytes()?;
        for a in &self.manifest.archives{
            let p=checked_join(&self.root,&a.relative_path)?;
            let(n,d,_)=hash_file(&p,a.bytes)?;
            require(n==a.bytes&&d==a.sha256,"archive changed during audit")?;
        }
        self.verify_manifest()
    }
}
pub fn begin_generation_audit(out_dir:&Path,max_chunks:usize,max_raw_bytes:u64,
    max_member_bytes:u64,max_archive_bytes:u64,max_total_archive_bytes:u64)->R<GenerationAuditView>{
    require(max_chunks>0&&max_chunks<=MAX_CHUNKS&&max_raw_bytes>0&&max_member_bytes>0
        &&max_member_bytes<=MAX_FILE_BYTES&&max_archive_bytes>0&&max_archive_bytes<=MAX_ARCHIVE_BYTES
        &&max_total_archive_bytes>=max_archive_bytes,"invalid audit budgets")?;
    let out=checked_dir(out_dir)?;let(m,bytes)=parse_manifest(&out.join(ROOT_MANIFEST))?;
    require(m.chunk_count<=max_chunks&&m.anvil_bytes<=max_raw_bytes&&
        m.raw_files.iter().all(|f|f.bytes<=max_member_bytes),"audit source budget")?;
    let mut total=0u64;
    for a in &m.archives{
        require(a.bytes<=max_archive_bytes,"audit archive byte budget")?;
        total=add(total,a.bytes)?;require(total<=max_total_archive_bytes,"audit total archive byte budget")?;
    }
    let root=checked_join(&out,&format!("generations/{}",m.generation))?;checked_dir(&root)?;
    let view=GenerationAuditView{out,root,manifest:m,manifest_bytes:bytes,max_raw_bytes,max_member_bytes,max_archive_bytes};
    view.verify_manifest()?;view.verify_raw_bytes()?;Ok(view)
}
/// Exports an unmodified saved ARW generation back to its verified raw Anvil
/// directory image using `ImmutableExportGuard`.
pub fn export_arw_to_anvil(arw_source:&Path,out_dimension_dir:&Path,c:&dyn StreamCompressor)->R<ExportStats>{
    let guard=ImmutableExportGuard::new();
    export_arw_to_anvil_with_guard(arw_source,out_dimension_dir,c,&guard)
}
pub fn export_arw_to_anvil_with_guard(
    arw_source:&Path,out_dimension_dir:&Path,c:&dyn StreamCompressor,g:&dyn ArchiveExportGuard,
)->R<ExportStats>{
    let start=Instant::now();let opened=open_export_source(arw_source,c)?;let root=opened.root;let m=opened.manifest;
    g.verify_unmodified(&root,&m)?;generation_immutable_layout(&root,&m)?;verify_raw(&root,&m)?;
    let parent=checked_dir(out_dimension_dir.parent().ok_or_else(||invalid("export parent required"))?)?;
    let leaf=out_dimension_dir.file_name().ok_or_else(||invalid("export destination name"))?;let dest=parent.join(leaf);
    require(!dest.starts_with(&root)&&!root.starts_with(&dest),"export overlaps source bundle")?;
    // Native barrier unavailable => fail before lock/staging mutation.
    g.sync_dir(&parent)?;
    let lock=OutputLock::acquire(&parent)?;
    let result=(||{
    if exists(&dest)?{return Err(MigrateError::Exists);}
    let staging=parent.join(new_nonce(".arw-export-staging")?);fs::create_dir(&staging)?;
    let raw=root.join("raw");for d in &m.raw_dirs{fs::create_dir(staging.join(rel_path(d)?))?;}
    for r in &m.raw_files{copy_exact(&checked_join(&raw,&r.relative_path)?,&staging.join(rel_path(&r.relative_path)?),r)?;}
    let(files,dirs)=scan_tree(&staging)?;require(content_fingerprint(&files,&dirs)==m.source_fingerprint,"export byte readback mismatch")?;
    scan_mca(&staging,&files)?;for d in m.raw_dirs.iter().rev(){g.sync_dir(&staging.join(rel_path(d)?))?;}g.sync_dir(&staging)?;
    g.verify_unmodified(&root,&m)?;generation_immutable_layout(&root,&m)?;validate_archive_files(&root,&m,c)?;
    if let Err(e)=g.publish_new_dimension(&staging,&dest){return match exists(&dest){Ok(false)=>Err(e),_=>Err(MigrateError::PublishUnknown)};}
    let(out_files,out_dirs)=scan_tree(&dest).map_err(|_|MigrateError::PublishUnknown)?;
    if content_fingerprint(&out_files,&out_dirs)!=m.source_fingerprint{return Err(MigrateError::PublishUnknown);}
    let count=|dir:&str|m.raw_files.iter().filter(|f|f.relative_path.starts_with(dir)&&f.relative_path.ends_with(".mca")).count();
    Ok(ExportStats{chunk_count:m.chunk_count,region_files:count("region/"),entity_region_files:count("entities/"),poi_region_files:count("poi/"),files_written:m.raw_files.len(),anvil_bytes:m.anvil_bytes,elapsed_ms:elapsed(start)})
    })();
    lock.finish(result)
}
#[cfg(test)]
mod tests{
    use super::*;
    #[cfg(unix)]
    use super::super::container::NoneCompressor;
    fn unpack(words:&[i64],i:usize,bits:usize)->u64{
        let per=64/bits;let mask=if bits==64{u64::MAX}else{(1u64<<bits)-1};((words[i/per]as u64)>>((i%per)*bits))&mask
    }
    #[test]fn pack_one_bit(){let a=vec![1usize;65];assert_eq!(pack_vanilla_long_array(&a,1),vec![-1,1]);}
    #[test]fn pack_four_bit(){let a:Vec<_>=(0..16).collect();assert_eq!(pack_vanilla_long_array(&a,4),vec![0xfedcba9876543210u64 as i64]);}
    #[test]fn pack_nonspanning_5_6_8_12(){
        for bits in [5usize,6,8,12]{let per=64/bits;let mask=(1usize<<bits)-1;let src:Vec<_>=(0..per*3+1).map(|i|(i*13+7)&mask).collect();
            let p=try_pack_vanilla_long_array(&src,bits).unwrap();assert_eq!(p.len(),src.len().div_ceil(per));for(i,&x)in src.iter().enumerate(){assert_eq!(unpack(&p,i,bits),x as u64);}
            if per*bits<64{for &w in &p{assert_eq!((w as u64)>>(per*bits),0);}}
        }
    }
    #[test]fn pack_invalid(){assert!(try_pack_vanilla_long_array(&[16],4).is_err());assert!(try_pack_vanilla_long_array(&[1],0).is_err());assert!(try_pack_vanilla_long_array(&[0],65).is_err());}
    #[test]fn negative_region_and_slot(){assert_eq!(region_of(-1,-33),(-1,-2));assert_eq!(coord(-1,-1,1023).unwrap(),(-1,-1));assert!(coord(i32::MAX,0,0).is_err());}
    #[test]fn topology_boundary(){assert_eq!(topology(TopologyMode::default(),8192).unwrap(),TopologyKind::Monolithic);assert_eq!(topology(TopologyMode::default(),8193).unwrap(),TopologyKind::Sharded);assert!(topology(TopologyMode::Auto{monolithic_max_chunks:0},1).is_err());}
    #[test]fn content_not_metadata(){let mut f=RawFileRecord{relative_path:"region/r.0.0.mca".into(),bytes:1,sha256:sha(b"a"),mtime_negative:false,mtime_seconds:1,mtime_nanos:0};
        let old=content_fingerprint(&[f.clone()],&["region".into()]);f.sha256=sha(b"b");assert_ne!(old,content_fingerprint(&[f],&["region".into()]));}
    #[test]fn paths_reject_traversal(){for p in ["../region/a","region/../a","/tmp/a","region//a","region/NUL.mca","region/a."]{assert!(rel_path(p).is_err(),"{p}");}assert!(rel_path("region/r.-1.0.mca").is_ok());}

    // Text-only test snippets. Temporary files are solely owned fixtures.
    // Actual producer/native adapter acceptance must additionally compare
    // independently extracted complete terrain and source/opaque NBT.
    #[cfg(unix)]
    mod fs_fixture{
        use super::*;
        struct Temp{root:PathBuf}
        impl Temp{fn new()->Self{let root=std::env::temp_dir().join(new_nonce("arw-fixture").unwrap());fs::create_dir(&root).unwrap();Self{root}}}
        impl Drop for Temp{fn drop(&mut self){if let Err(e)=fs::remove_dir_all(&self.root){eprintln!("migrate fixture cleanup: {e}");}}}
        fn utf(b:&mut Vec<u8>,s:&str){b.extend_from_slice(&(s.len()as u16).to_be_bytes());b.extend_from_slice(s.as_bytes());}
        fn head(b:&mut Vec<u8>,tag:u8,name:&str){b.push(tag);utf(b,name);}
        fn int(b:&mut Vec<u8>,name:&str,x:i32){head(b,3,name);b.extend_from_slice(&x.to_be_bytes());}
        fn str_tag(b:&mut Vec<u8>,name:&str,s:&str){head(b,8,name);utf(b,s);}
        fn list(b:&mut Vec<u8>,name:&str,kind:u8,n:i32){head(b,9,name);b.push(kind);b.extend_from_slice(&n.to_be_bytes());}
        fn nbt(cx:i32,cz:i32)->Vec<u8>{
            let mut b=Vec::new();head(&mut b,10,"");int(&mut b,"DataVersion",5023);int(&mut b,"xPos",cx);int(&mut b,"zPos",cz);int(&mut b,"yPos",-4);str_tag(&mut b,"Status","minecraft:full");
            list(&mut b,"sections",10,1);head(&mut b,1,"Y");b.push((-4i8)as u8);
            head(&mut b,10,"block_states");list(&mut b,"palette",10,1);str_tag(&mut b,"Name","minecraft:stone");b.push(0);b.push(0);
            head(&mut b,10,"biomes");list(&mut b,"palette",8,1);utf(&mut b,"minecraft:plains");b.push(0);b.push(0);
            head(&mut b,10,"Heightmaps");b.push(0);list(&mut b,"block_entities",10,0);b.push(0);b
        }
        fn mca(cx:i32,cz:i32)->Vec<u8>{
            let body=nbt(cx,cz);let mut b=vec![0u8;3*4096];let slot=(cz.rem_euclid(32)*32+cx.rem_euclid(32))as usize;
            b[slot*4+2]=2;b[slot*4+3]=1;let n=(body.len()+1)as u32;b[8192..8196].copy_from_slice(&n.to_be_bytes());
            b[8196]=3;b[8197..8197+body.len()].copy_from_slice(&body);b
        }
        fn fixture(t:&Temp)->PathBuf{
            let src=t.root.join("source");fs::create_dir(&src).unwrap();fs::create_dir(src.join("region")).unwrap();
            fs::create_dir(src.join("entities")).unwrap();fs::create_dir(src.join("poi")).unwrap();
            fs::write(src.join("region/r.-1.-1.mca"),mca(-1,-1)).unwrap();fs::write(src.join("region/r.0.0.mca"),mca(0,0)).unwrap();
            fs::write(src.join("poi/r.0.0.mca"),vec![0;8192]).unwrap();fs::write(src.join("dimension-extra.bin"),b"opaque fixture").unwrap();src
        }
        struct Lease(PathBuf);
        impl SourceSnapshotLease for Lease{fn root(&self)->&Path{&self.0}fn generation(&self)->&str{"private-fixture"}fn verify(&self)->R<()>{Ok(())}}
        struct Adapter;
        impl AnvilMigrationAdapter for Adapter{
            fn acquire_snapshot<'a>(&'a self,root:&Path)->R<Box<dyn SourceSnapshotLease+'a>>{Ok(Box::new(Lease(root.into())))}
            fn project(&self,root:&Path,chunks:BTreeMap<(i32,i32),DecodedChunk>,_displays:Vec<ExtractedDisplayProp>,_:&AutoMigrateConfig)->R<ProjectedAnvil>{
                // Fixture-specific known NBT, NOT general block-ID reverse
                // registry or opaque entity importer. Verify supplied bytes
                // match fixture independently before constructing its model.
                let mut out=Vec::new();for(cx,cz)in chunks.keys().copied(){
                    let(rx,rz)=region_of(cx,cz);let b=read_bounded(&root.join(format!("region/r.{rx}.{rz}.mca")),12288)?;
                    require(b.len()==12288&&b[8192..]==mca(cx,cz)[8192..],"unexpected fixture payload")?;
                    out.push(ArwChunkInput{cx,cz,block_palette:vec!["minecraft:air".into(),"minecraft:stone".into()],biome_palette:vec!["minecraft:plains".into()],
                        block_sections:(0..24).map(|i|ChunkBlockSectionInput::Uniform(if i==0{1}else{0})).collect(),
                        biome_sections:(0..24).map(|_|ChunkBiomeSectionInput::Uniform(0)).collect(),block_entities:vec![],light_payload:None,wire_payload:None});
                }
                Ok(ProjectedAnvil{section_min_y:-4,section_count:24,chunks:out,display_scene:DisplayScene::from_entities(vec![])})
            }
            fn revision(&self)->[u8;32]{sha(b"fixture model only")}
            fn compressor_binding(&self,_:&AutoMigrateConfig,_:&dyn StreamCompressor)->R<[u8;32]>{Ok(sha(b"fixture none"))}
            fn verify_output_quiesced(&self,_:&Path)->R<()>{Ok(())}
        }
        struct Guard;
        impl ArchiveExportGuard for Guard{fn verify_unmodified(&self,_:&Path,_:&MigrationManifest)->R<()>{Ok(())}} // private fixture only
        fn convert(src:&Path,out:&Path,cfg:&AutoMigrateConfig)->MigrationStats{auto_migrate_dimension_with_adapter(src,out,cfg,&NoneCompressor,&Adapter).unwrap()}
        fn model(root:&Path,cfg:&AutoMigrateConfig)->ProjectedAnvil{
            let chunks:BTreeMap<_,_>=load_region_dir(&root.join("region")).unwrap().into_iter().collect();Adapter.project(root,chunks,vec![],cfg).unwrap()
        }
        #[test]fn monolithic_raw_and_normalized_roundtrip(){
            let t=Temp::new();let src=fixture(&t);let out=t.root.join("arw");let dst=t.root.join("restored");let cfg=AutoMigrateConfig::default();
            let s=convert(&src,&out,&cfg);assert_eq!(s.chunk_count,2);assert_eq!(s.topology,"monolithic");
            let opened=open_current_generation(&out,&NoneCompressor).unwrap();assert_eq!(opened.manifest.archives.len(),1);
            let e=export_arw_to_anvil_with_guard(&out,&dst,&NoneCompressor,&Guard).unwrap();assert_eq!(e.region_files,2);assert_eq!(e.poi_region_files,1);
            let(a,ad)=scan_tree(&src).unwrap();let(b,bd)=scan_tree(&dst).unwrap();assert_eq!(content_fingerprint(&a,&ad),content_fingerprint(&b,&bd));
            let a=model(&src,&cfg);let b=model(&dst,&cfg);let by:BTreeMap<_,_>=b.chunks.iter().map(|c|((c.cx,c.cz),c)).collect();
            for x in &a.chunks{assert!(equal_chunk(x,by[&(x.cx,x.cz)]));}
            // Fixture-known model and byte equality only; real project
            // integration must use actual complete native adapter here.
        }
        #[test]fn sharded_negative_positive(){
            let t=Temp::new();let src=fixture(&t);let out=t.root.join("arw");let cfg=AutoMigrateConfig{topology:TopologyMode::ForceSharded,..AutoMigrateConfig::default()};
            let s=convert(&src,&out,&cfg);assert_eq!(s.topology,"sharded");
            let g=open_current_generation(&out,&NoneCompressor).unwrap();assert!(g.root.join("regions/r.-1.-1.arw").is_file());assert!(g.root.join("regions/r.0.0.arw").is_file());
            assert_eq!(g.manifest.archives.len(),2);
        }
        #[test]fn content_change_triggers_new_generation_and_original_preserved(){
            let t=Temp::new();let src=fixture(&t);let out=t.root.join("arw");let cfg=AutoMigrateConfig{keep_legacy_anvil:false,..AutoMigrateConfig::default()};
            let path=src.join("region/r.0.0.mca");let original=fs::read(&path).unwrap();assert!(!convert(&src,&out,&cfg).skipped_up_to_date);
            let first=open_current_generation(&out,&NoneCompressor).unwrap();assert!(convert(&src,&out,&cfg).skipped_up_to_date);assert_eq!(fs::read(&path).unwrap(),original);
            let mut modified=original;modified[4096]=1;fs::write(&path,&modified).unwrap();assert!(!convert(&src,&out,&cfg).skipped_up_to_date);
            let second=open_current_generation(&out,&NoneCompressor).unwrap();assert_ne!(first.manifest.generation,second.manifest.generation);
            assert_eq!(fs::read(&path).unwrap(),modified);assert!(first.root.is_dir());
        }
        #[test]fn export_rejects_wal_artifact_and_existing_target(){
            let t=Temp::new();let src=fixture(&t);let out=t.root.join("arw");let cfg=AutoMigrateConfig{topology:TopologyMode::ForceSharded,..AutoMigrateConfig::default()};
            convert(&src,&out,&cfg);let g=open_current_generation(&out,&NoneCompressor).unwrap();let dst=t.root.join("destination");fs::create_dir(&dst).unwrap();
            assert!(export_arw_to_anvil_with_guard(&out,&dst,&NoneCompressor,&Guard).is_err());
            fs::write(g.root.join("regions/r.0.0.arw.wal"),b"opaque WAL").unwrap();
            assert!(export_arw_to_anvil_with_guard(&out,&t.root.join("fresh"),&NoneCompressor,&Guard).is_err());
        }
        #[test]fn external_sidecar_and_sector_overlap(){
            let t=Temp::new();let src=fixture(&t);let p=src.join("region/r.0.0.mca");let mut b=mca(0,0);
            b[8192..8196].copy_from_slice(&1u32.to_be_bytes());b[8196]=0x83;fs::write(&p,&b).unwrap();
            let(f,_)=scan_tree(&src).unwrap();assert!(scan_mca(&src,&f).is_err());
            fs::write(src.join("region/c.0.0.mcc"),nbt(0,0)).unwrap();let(f,_)=scan_tree(&src).unwrap();assert!(scan_mca(&src,&f).is_ok());
            b[6]=2;b[7]=1;fs::write(&p,&b).unwrap();let(f,_)=scan_tree(&src).unwrap();assert!(scan_mca(&src,&f).is_err());
        }
        #[test]fn source_output_overlap_before_write(){
            let t=Temp::new();let src=fixture(&t);let bad=src.join("new");assert!(prepare_output(&src,&src,&bad).is_err());assert!(!bad.exists());
        }
    }

    #[test]
    fn official_adapter_projects_real_chunks_and_pinned_lease_detects_staleness() {
        let adapter = OfficialAnvilMigrationAdapter::new().unwrap();
        let stone = arrow_protocol::generated::blocks::resolve_block_state("minecraft:stone", &[]).unwrap() as u32;
        let stairs = arrow_protocol::generated::blocks::resolve_block_state(
            "minecraft:oak_stairs",
            &[("facing", "north"), ("half", "bottom"), ("shape", "straight"), ("waterlogged", "false")],
        )
        .unwrap() as u32;
        let mut chunk = DecodedChunk::empty(0, 0);
        chunk.set_block(1, 64, 1, stone);
        chunk.set_block(2, 64, 2, stairs);
        chunk.fill_biome("minecraft:plains");
        let chest_type = arrow_protocol::generated::registries::block_entity_type::by_name("minecraft:chest").unwrap();
        chunk.block_entities.push(arrow_protocol::packets::chunk::BlockEntityData {
            local_x: 3,
            y: 64,
            local_z: 4,
            block_entity_type: chest_type,
            nbt: Some(NbtTag::Compound(NbtCompound::new().with("CustomName", NbtTag::String("\"Test\"".into())))),
        });
        let chunks = BTreeMap::from([((0, 0), chunk)]);
        let projected = adapter
            .project(Path::new("."), chunks, Vec::new(), &AutoMigrateConfig::default())
            .unwrap();
        assert_eq!(projected.section_min_y, -4);
        assert_eq!(projected.section_count, 24);
        assert_eq!(projected.chunks.len(), 1);
        let c = &projected.chunks[0];
        assert!(c.block_palette.iter().any(|s| s == "minecraft:stone"));
        assert!(c.block_palette.iter().any(|s| {
            s == "minecraft:oak_stairs[facing=north,half=bottom,shape=straight,waterlogged=false]"
        }));
        assert_eq!(c.biome_palette, vec!["minecraft:plains".to_owned()]);
        assert_eq!(c.block_entities.len(), 1);
        assert_eq!((c.block_entities[0].x, c.block_entities[0].y, c.block_entities[0].z), (3, 64, 4));
        assert_eq!(c.block_entities[0].id, "minecraft:chest");

        // PinnedDirectoryLease detects file modification on verify().
        let root = std::env::temp_dir().join(new_nonce("arw-lease-test").unwrap());
        fs::create_dir_all(root.join("region")).unwrap();
        let mca_path = root.join("region/r.0.0.mca");
        fs::write(&mca_path, vec![0u8; 8192]).unwrap();
        let lease = PinnedDirectoryLease::acquire(&root).unwrap();
        assert!(lease.verify().is_ok());
        fs::write(&mca_path, vec![1u8; 8192]).unwrap();
        assert!(matches!(lease.verify(), Err(MigrateError::Stale)));
        if let Err(e) = fs::remove_dir_all(&root) {
            eprintln!("lease test cleanup: {e}");
        }
    }
}
