#![forbid(unsafe_code)]
//! Official MC 26.3 worldgen assets, not a chunk generator. The pinned local
//! archive is read directly; no synthetic terrain or placement defaults.
//! Raw JSON and compressed NBT are retained alongside typed validated records.

use crate::block_props::{BlockStateTransforms,ExactBlockState};
use arrow_protocol::nbt::{NbtTag,NbtCompound,decode_named_compound};
use arrow_protocol::types::PacketReader;
use flate2::{Crc,read::DeflateDecoder,bufread::GzDecoder};
use serde_json::{Value,Map};
use sha2::{Digest,Sha256};
use std::collections::{BTreeMap,BTreeSet};
use std::fs::File;
use std::io::{Read,Cursor};
use std::path::Path;
use std::sync::Arc;
use parking_lot::Mutex;

const OUTER:&str="d052f14d7a173734fba553711e5b570162e2f2a313267ee31a21b975a679be64";
const INNER:&str="a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6";
const BLOCKS:&str="7a0de8aaf7b04d00c40b8ffdc4cfe75184cff2e821d336a020573201867105a4";
const BIOME_PARAMS:&str="ca63573e405dba0ef1010d6b324feeaa7d6b5c4dc895ffb6daf0988f1e44ef79";
const REGISTRIES:&str="51f62d56f8bd0e9134ee88dd9226b64e9e56cf6a32377540d44291bf47ecdac6";
const MIB:usize=1024*1024;
#[derive(Debug,thiserror::Error)]
pub enum AssetError{
    #[error("IO: {0}")] Io(#[from]std::io::Error),
    #[error("JSON: {0}")] Json(#[from]serde_json::Error),
    #[error("asset invalid: {0}")] Invalid(String),
    #[error("NBT: {0}")] Nbt(String),
    #[error(transparent)] Block(#[from]crate::block_props::BlockTransformError),
}
pub type AssetResult<T>=Result<T,AssetError>;
fn invalid(s:impl Into<String>)->AssetError{AssetError::Invalid(s.into())}
fn checked(cond:bool,msg:&str)->AssetResult<()>{if cond{Ok(())}else{Err(invalid(msg))}}
fn digest(b:&[u8])->String{format!("{:x}",Sha256::digest(b))}
fn pinned(b:&[u8],sha:&str,name:&str)->AssetResult<()>{
    if digest(b)!=sha{Err(invalid(format!("{name} SHA256 mismatch")))}else{Ok(())}
}
fn read_bounded(path:&Path,limit:usize)->AssetResult<Vec<u8>>{
    let file=File::open(path)?;
    if file.metadata()?.len()>limit as u64{return Err(invalid(format!("{} exceeds file bound",path.display())));}
    let mut out=Vec::new();file.take(limit as u64+1).read_to_end(&mut out)?;
    checked(out.len()<=limit,"file grew beyond bound")?;Ok(out)
}

#[derive(Clone,Debug)]
struct ZipEntry{offset:usize,compressed:usize,expanded:usize,crc:u32,flags:u16,method:u16}
struct ZipArchive<'a>{bytes:&'a[u8],directory:usize,entries:BTreeMap<String,ZipEntry>}
fn slice(b:&[u8],at:usize,len:usize)->AssetResult<&[u8]>{
    let end=at.checked_add(len).ok_or_else(||invalid("ZIP offset overflow"))?;
    b.get(at..end).ok_or_else(||invalid("ZIP truncated"))
}
fn le16(b:&[u8],at:usize)->AssetResult<u16>{
    Ok(u16::from_le_bytes(slice(b,at,2)?.try_into().map_err(|_|invalid("ZIP u16"))?))
}
fn le32(b:&[u8],at:usize)->AssetResult<u32>{
    Ok(u32::from_le_bytes(slice(b,at,4)?.try_into().map_err(|_|invalid("ZIP u32"))?))
}
fn usize32(v:u32)->AssetResult<usize>{usize::try_from(v).map_err(|_|invalid("ZIP size overflow"))}
impl<'a> ZipArchive<'a>{
    // Single-disk ZIP32 only, as the two pinned official archives are. Entry
    // names, CRC, flags, central/local lengths and exact deflate consumption
    // all checked. No files extracted; filenames never used as OS paths.
    fn open(bytes:&'a[u8])->AssetResult<Self>{
        checked(bytes.len()>=22,"short ZIP")?;
        let min=bytes.len().saturating_sub(22+65535);
        let e=(min..=bytes.len()-22).rev().find(|&i|
            bytes.get(i..i+4)==Some(b"PK\x05\x06") &&
            le16(bytes,i+20).is_ok_and(|n|i+22+usize::from(n)==bytes.len()))
            .ok_or_else(||invalid("ZIP EOCD missing"))?;
        checked(le16(bytes,e+4)?==0 && le16(bytes,e+6)?==0,"multi-disk ZIP unsupported")?;
        let count=usize::from(le16(bytes,e+10)?);
        checked(count==usize::from(le16(bytes,e+8)?) && count<65535,"ZIP count mismatch/ZIP64")?;
        let directory=usize32(le32(bytes,e+16)?)?;
        let length=usize32(le32(bytes,e+12)?)?;
        checked(directory.checked_add(length)==Some(e),"ZIP central directory bounds")?;
        let mut at=directory;let mut entries=BTreeMap::new();
        for _ in 0..count{
            checked(slice(bytes,at,4)?==b"PK\x01\x02","ZIP central header signature")?;
            let flags=le16(bytes,at+8)?;let method=le16(bytes,at+10)?;
            checked(flags&!0x0808==0 && matches!(method,0|8),"unsupported ZIP method/flags")?;
            checked(le16(bytes,at+34)?==0,"multi-disk local entry")?;
            let crc=le32(bytes,at+16)?;let compressed=usize32(le32(bytes,at+20)?)?;
            let expanded=usize32(le32(bytes,at+24)?)?;let offset=usize32(le32(bytes,at+42)?)?;
            let name_len=usize::from(le16(bytes,at+28)?);let extra=usize::from(le16(bytes,at+30)?);
            let comment=usize::from(le16(bytes,at+32)?);
            let name=std::str::from_utf8(slice(bytes,at+46,name_len)?).map_err(|_|invalid("ZIP invalid UTF8 name"))?;
            checked(!name.is_empty()&&!name.starts_with('/')&&!name.contains('\\')&&
                !name.split('/').any(|p|p==".."||p=="."),"unsafe ZIP entry name")?;
            checked(offset<directory && compressed<=bytes.len(),"ZIP local range")?;
            at=at.checked_add(46+name_len+extra+comment).ok_or_else(||invalid("ZIP directory overflow"))?;
            checked(at<=e,"ZIP central entry overflow")?;
            if entries.insert(name.to_owned(),ZipEntry{offset,compressed,expanded,crc,flags,method}).is_some(){
                return Err(invalid(format!("duplicate ZIP entry {name}")));
            }
        }
        checked(at==e,"ZIP directory trailing bytes")?;
        Ok(Self{bytes,directory,entries})
    }
    fn member(&self,name:&str,limit:usize)->AssetResult<Vec<u8>>{
        let ent=self.entries.get(name).ok_or_else(||invalid(format!("missing ZIP entry {name}")))?;
        checked(ent.expanded<=limit,"ZIP expanded member bound")?;
        let b=self.bytes;let at=ent.offset;
        checked(slice(b,at,4)?==b"PK\x03\x04","ZIP local header")?;
        checked(le16(b,at+6)?==ent.flags&&le16(b,at+8)?==ent.method,"ZIP local method/flags mismatch")?;
        let nl=usize::from(le16(b,at+26)?);let ex=usize::from(le16(b,at+28)?);
        checked(slice(b,at+30,nl)?==name.as_bytes(),"ZIP local name mismatch")?;
        let begin=at.checked_add(30+nl+ex).ok_or_else(||invalid("ZIP local offset overflow"))?;
        let end=begin.checked_add(ent.compressed).ok_or_else(||invalid("ZIP local size overflow"))?;
        checked(end<=self.directory,"ZIP member intersects directory")?;
        let raw=slice(b,begin,ent.compressed)?;
        if ent.flags&8==0{
            checked(le32(b,at+14)?==ent.crc&&usize32(le32(b,at+18)?)?==ent.compressed&&usize32(le32(b,at+22)?)?==ent.expanded,
                "ZIP local CRC/size mismatch")?;
        }else{
            let d=if slice(b,end,4)?==b"PK\x07\x08"{end+4}else{end};
            checked(d+12<=self.directory&&le32(b,d)?==ent.crc&&usize32(le32(b,d+4)?)?==ent.compressed&&usize32(le32(b,d+8)?)?==ent.expanded,
                "ZIP descriptor mismatch")?;
        }
        let data=if ent.method==0{raw.to_vec()}else{
            let mut decoder=DeflateDecoder::new(raw);let mut out=Vec::new();
            (&mut decoder).take(ent.expanded as u64+1).read_to_end(&mut out)?;
            checked(decoder.total_in()==raw.len() as u64,"ZIP deflate trailing bytes")?;out
        };
        checked(data.len()==ent.expanded,"ZIP decompressed size mismatch")?;
        let mut crc=Crc::new();crc.update(&data);checked(crc.sum()==ent.crc,"ZIP CRC mismatch")?;
        Ok(data)
    }
}

#[derive(Debug,Clone)]
pub struct TemplateBlock { pub position:[i32;3],pub palette_index:usize,pub block_entity:Option<NbtCompound> }
#[derive(Debug,Clone)]
pub struct TemplateEntity { pub position:[f64;3],pub block_position:[i32;3],pub nbt:NbtCompound }
#[derive(Debug,Clone)]
pub struct StructureTemplate {
    pub size:[i32;3],pub data_version:i32,
    pub palettes:Vec<Vec<u32>>,pub blocks:Vec<TemplateBlock>,pub entities:Vec<TemplateEntity>,
    /// Original GZip+NBT, retains exact tag layout and any block/entity payload.
    pub compressed_nbt:Vec<u8>,
}
fn compound(t:&NbtTag)->AssetResult<&NbtCompound>{if let NbtTag::Compound(c)=t{Ok(c)}else{Err(invalid("expected NBT compound"))}}
fn list(t:&NbtTag)->AssetResult<&[NbtTag]>{if let NbtTag::List(v)=t{Ok(v)}else{Err(invalid("expected NBT list"))}}
fn field<'a>(c:&'a NbtCompound,k:&str)->AssetResult<&'a NbtTag>{c.get(k).ok_or_else(||invalid(format!("missing NBT field {k}")))}
fn nbt_int(t:&NbtTag)->AssetResult<i32>{if let NbtTag::Int(n)=t{Ok(*n)}else{Err(invalid("expected NBT int"))}}
fn nbt_double(t:&NbtTag)->AssetResult<f64>{if let NbtTag::Double(n)=t && n.is_finite(){return Ok(*n);}Err(invalid("expected finite NBT double"))}
fn nbt_str(t:&NbtTag)->AssetResult<String>{if let NbtTag::String(s)=t{Ok(s.clone())}else{Err(invalid("expected NBT string"))}}
fn triple_i(t:&NbtTag)->AssetResult<[i32;3]>{let a=list(t)?;checked(a.len()==3,"NBT position requires 3 ints")?;Ok([nbt_int(&a[0])?,nbt_int(&a[1])?,nbt_int(&a[2])?])}
fn triple_f(t:&NbtTag)->AssetResult<[f64;3]>{let a=list(t)?;checked(a.len()==3,"NBT position requires 3 doubles")?;Ok([nbt_double(&a[0])?,nbt_double(&a[1])?,nbt_double(&a[2])?])}
fn verify_compound(c:&NbtCompound)->AssetResult<()>{
    let mut seen=BTreeSet::new();
    for (k,v) in c.entries(){
        checked(seen.insert(k.as_str()),"duplicate NBT compound key")?;verify_tag(v)?;
    }Ok(())
}
fn verify_tag(v:&NbtTag)->AssetResult<()>{match v{NbtTag::Compound(c)=>verify_compound(c),NbtTag::List(v)=>{for x in v{verify_tag(x)?;}Ok(())},_=>Ok(())}}
fn palette_state(t:&NbtTag,states:&BlockStateTransforms)->AssetResult<u32>{
    let c=compound(t)?;let name=nbt_str(field(c,"id")?)?;
    let mut props=BTreeMap::new();
    if let Some(t)=c.get("properties"){
        for (k,v) in compound(t)?.entries(){props.insert(k.clone(),nbt_str(v)?);}
    }
    let desc=ExactBlockState{name,properties:props};
    states.resolve_exact(&desc).ok_or_else(||invalid(format!("unknown/incomplete palette state {desc:?}")))
}
impl StructureTemplate {
    fn parse(raw:Vec<u8>,states:&BlockStateTransforms)->AssetResult<Self>{
        // Largest pinned decompressed template is ~1.03 MiB. This per-file
        // byte bound is deliberately ample, not a node/block-count truncation.
        let mut decode=GzDecoder::new(Cursor::new(raw.as_slice()));let mut binary=Vec::new();
        (&mut decode).take((16*MIB+1) as u64).read_to_end(&mut binary)?;
        checked(binary.len()<=16*MIB,"structure GZip bound")?;
        checked(decode.get_ref().position()==raw.len() as u64,"structure GZip trailing bytes")?;
        let mut reader=PacketReader::new(&binary);
        let (root_name,root)=decode_named_compound(&mut reader).map_err(|e|AssetError::Nbt(e.to_string()))?;
        checked(root_name.is_empty()&&reader.is_empty(),"structure root/trailing bytes")?;
        verify_compound(&root)?;
        let size=triple_i(field(&root,"size")?)?;
        checked(size.iter().all(|n|*n>=0&&*n<=2048),"invalid structure size")?;
        let data_version=nbt_int(field(&root,"DataVersion")?)?;
        let palettes=match(root.get("palette"),root.get("palettes")){
            (Some(p),None)=>vec![list(p)?.iter().map(|t|palette_state(t,states)).collect::<AssetResult<Vec<_>>>()?],
            (None,Some(ps))=>list(ps)?.iter().map(|p|list(p)?.iter().map(|t|palette_state(t,states)).collect::<AssetResult<Vec<_>>>()).collect::<AssetResult<Vec<_>>>()?,
            _=>return Err(invalid("structure must have palette XOR palettes")),
        };
        checked(!palettes.is_empty() && palettes.iter().all(|p|p.len()==palettes[0].len()),"empty/mismatched palettes")?;
        let mut blocks=Vec::new();let mut occupied=BTreeSet::new();
        for b in list(field(&root,"blocks")?)?{
            let c=compound(b)?;let position=triple_i(field(c,"pos")?)?;
            checked(position.iter().zip(size).all(|(&v,n)|v>=0&&v<n),"structure block out of bounds")?;
            checked(occupied.insert(position),"duplicate placed block")?;
            let palette_index=usize::try_from(nbt_int(field(c,"state")?)?).map_err(|_|invalid("negative palette index"))?;
            checked(palette_index<palettes[0].len(),"palette index out of bounds")?;
            let block_entity=c.get("nbt").map(compound).transpose()?.cloned();
            blocks.push(TemplateBlock{position,palette_index,block_entity});
        }
        let mut entities=Vec::new();
        for e in list(field(&root,"entities")?)?{
            let c=compound(e)?;let position=triple_f(field(c,"pos")?)?;let block_position=triple_i(field(c,"blockPos")?)?;
            let nbt=compound(field(c,"nbt")?)?.clone();
            entities.push(TemplateEntity{position,block_position,nbt});
        }
        Ok(Self{size,data_version,palettes,blocks,entities,compressed_nbt:raw})
    }
}

/// Small immutable planning index of the actual pinned NBT, retained at
/// validation time. The planner needs template sizes and Jigsaw block
/// metadata, not repeated decompression and scans of every ordinary block.
#[derive(Debug)]
pub(crate) struct TemplatePlanningData{
    pub size:[i32;3],
    pub connector_palettes:Vec<Vec<TemplateConnectorSource>>,
}
#[derive(Debug)]
pub(crate) struct TemplateConnectorSource{
    pub position:[i32;3],pub state:u32,pub nbt:Option<NbtCompound>,
}
impl TemplatePlanningData{
    fn from_template(t:&StructureTemplate,states:&BlockStateTransforms)->AssetResult<Self>{
        let mut connector_palettes=Vec::with_capacity(t.palettes.len());
        for palette in &t.palettes{
            let mut entries=Vec::new();
            for b in &t.blocks{
                let state=*palette.get(b.palette_index).ok_or_else(||invalid("connector palette index"))?;
                let desc=states.describe(state).ok_or_else(||invalid("connector state missing"))?;
                if desc.name=="minecraft:jigsaw"{
                    entries.push(TemplateConnectorSource{position:b.position,state,nbt:b.block_entity.clone()});
                }
            }
            connector_palettes.push(entries);
        }
        Ok(Self{size:t.size,connector_palettes})
    }
}

/// Immutable official compressed records are validated once while the JAR
/// is loaded and decompressed on demand. Only hot decoded templates are
/// retained; callers pin an Arc until their projection completes. The
/// budgets govern retention, never whether a template is valid or readable.
const TEMPLATE_CACHE_ENTRIES: usize = 32;
const TEMPLATE_CACHE_WEIGHT: usize = 100_000;

#[derive(Debug, Default)]
struct TemplateCache {
    entries: BTreeMap<String, Arc<StructureTemplate>>,
    recent: std::collections::VecDeque<String>,
    weight: usize,
}
impl TemplateCache {
    fn weight(template: &StructureTemplate) -> usize {
        template.blocks.len() + template.entities.len()
    }
    fn touch(&mut self, key: &str) {
        self.recent.retain(|name| name != key);
        self.recent.push_back(key.to_owned());
    }
    fn get(&mut self, key: &str) -> Option<Arc<StructureTemplate>> {
        let found = Arc::clone(self.entries.get(key)?);
        self.touch(key);
        Some(found)
    }
    fn insert(&mut self, key: &str, value: Arc<StructureTemplate>) -> Arc<StructureTemplate> {
        if let Some(already) = self.get(key) {
            return already;
        }
        let weight = Self::weight(&value);
        if weight > TEMPLATE_CACHE_WEIGHT {
            return value;
        }
        while self.entries.len() >= TEMPLATE_CACHE_ENTRIES ||
              self.weight + weight > TEMPLATE_CACHE_WEIGHT {
            if let Some(old) = self.recent.pop_front() {
                if let Some(removed) = self.entries.remove(&old) {
                    self.weight -= Self::weight(&removed);
                }
            } else {
                break;
            }
        }
        self.weight += weight;
        self.entries.insert(key.to_owned(), Arc::clone(&value));
        self.touch(key);
        value
    }
}

#[derive(Debug)]
pub struct TemplateStore {
    compressed: BTreeMap<String, Vec<u8>>,
    planning: BTreeMap<String, TemplatePlanningData>,
    native_payload_blocks:BTreeSet<String>,
    states: Arc<BlockStateTransforms>,
    decoded: Mutex<TemplateCache>,
}
impl TemplateStore {
    fn new(compressed: BTreeMap<String, Vec<u8>>, planning:BTreeMap<String,TemplatePlanningData>,
        native_payload_blocks:BTreeSet<String>,states: Arc<BlockStateTransforms>) -> Self {
        Self { compressed, planning,native_payload_blocks,states, decoded: Mutex::new(TemplateCache::default()) }
    }
    /// Reject even NBT-less final-state replacements for block families
    /// that demonstrably own block-entity payloads in the official templates
    /// (e.g. a campfire Jigsaw final_state). Never substitute bare blocks
    /// for a known native block-entity family.
    pub(crate) fn has_observed_native_payload(&self,state:u32)->AssetResult<bool>{
        let desc=self.states.describe(state).ok_or_else(||invalid("unknown template block state"))?;
        Ok(self.native_payload_blocks.contains(&desc.name))
    }
    pub(crate) fn planning(&self,name:&str)->AssetResult<&TemplatePlanningData>{
        self.planning.get(name).ok_or_else(||invalid(format!("missing official template planning data {name}")))
    }
    pub fn len(&self) -> usize {
        self.compressed.len()
    }
    pub fn is_empty(&self) -> bool {
        self.compressed.is_empty()
    }
    pub fn contains_key(&self, name: &str) -> bool {
        self.compressed.contains_key(name)
    }
    pub fn get(&self, name: &str) -> AssetResult<Arc<StructureTemplate>> {
        if let Some(template) = self.decoded.lock().get(name) {
            return Ok(template);
        }
        let raw = self.compressed.get(name)
            .ok_or_else(|| invalid(format!("missing official template {name}")))?;
        let template = Arc::new(StructureTemplate::parse(raw.clone(), &self.states)
            .map_err(|err| invalid(format!("{name}: {err}")))?);
        Ok(self.decoded.lock().insert(name, template))
    }
    #[cfg(test)]
    pub(crate) fn iter(&self) -> impl Iterator<Item=(&String, Arc<StructureTemplate>)> {
        self.compressed.keys().map(|key| (key, self.get(key)
            .expect("previously validated official template must decode")))
    }
}

#[cfg(test)]
mod template_cache_tests {
    use super::*;
    #[test]
    fn bounded_official_template_cache_retains_real_records() {
        let generated = std::env::var_os("ARROW_GENERATED_DIR")
            .map(std::path::PathBuf::from)
            .expect("ARROW_GENERATED_DIR must point to the official 26.3 assets");
        let assets = WorldgenAssets::load(&generated.join("server.jar"), &generated.join("reports"))
            .expect("official JAR must parse");
        assert_eq!(assets.structure_sets.len(), 21);
        assert_eq!(assets.structures.len(), 52);
        assert_eq!(assets.templates.len(), 1511);
        assert!(assets.templates.decoded.lock().entries.is_empty());
        let pinned = assets.templates.get("minecraft:igloo/top").expect("real igloo");
        assert_eq!(pinned.size, [7,5,8]);
        assert_eq!(pinned.blocks.len(),152);
        assert!(Arc::ptr_eq(&pinned, &assets.templates.get("minecraft:igloo/top").unwrap()));
        let keys: Vec<_> = assets.templates.compressed.keys().take(TEMPLATE_CACHE_ENTRIES*3).cloned().collect();
        for key in keys {
            assert!(!assets.templates.get(&key).unwrap().compressed_nbt.is_empty());
            let cache = assets.templates.decoded.lock();
            assert!(cache.entries.len() <= TEMPLATE_CACHE_ENTRIES);
            assert!(cache.weight <= TEMPLATE_CACHE_WEIGHT);
        }
        assert_eq!(pinned.blocks.len(),152);
        assert!(assets.templates.get("minecraft:not_a_real_template").is_err());
    }
}

type Object=Map<String,Value>;
fn object(v:&Value)->AssetResult<&Object>{v.as_object().ok_or_else(||invalid("expected JSON object"))}
fn arr(v:&Value)->AssetResult<&[Value]>{v.as_array().map(Vec::as_slice).ok_or_else(||invalid("expected JSON array"))}
fn get<'a>(o:&'a Object,k:&str)->AssetResult<&'a Value>{o.get(k).ok_or_else(||invalid(format!("missing JSON field {k}")))}
fn strv(v:&Value)->AssetResult<&str>{v.as_str().ok_or_else(||invalid("expected JSON string"))}
fn string(v:&Value)->AssetResult<String>{Ok(strv(v)?.to_owned())}
fn num(v:&Value)->AssetResult<f64>{v.as_f64().filter(|v|v.is_finite()).ok_or_else(||invalid("expected finite JSON number"))}
fn int(v:&Value)->AssetResult<i32>{v.as_i64().and_then(|n|i32::try_from(n).ok()).ok_or_else(||invalid("expected JSON i32"))}
fn boolean(v:&Value)->AssetResult<bool>{v.as_bool().ok_or_else(||invalid("expected JSON bool"))}
fn id(v:&Value)->AssetResult<String>{
    let s=strv(v)?;let plain=s.strip_prefix('#').unwrap_or(s);
    let Some((ns,path))=plain.split_once(':') else{return Err(invalid(format!("invalid resource ID {s}")));};
    checked(!ns.is_empty()&&!path.is_empty()&&ns.bytes().all(|b|b.is_ascii_lowercase()||b.is_ascii_digit()||b"_.-".contains(&b))
        &&path.bytes().all(|b|b.is_ascii_lowercase()||b.is_ascii_digit()||b"_.-/".contains(&b)),"invalid resource ID")?;
    Ok(s.to_owned())
}
fn keys(o:&Object,required:&[&str],optional:&[&str])->AssetResult<()>{
    for k in required{get(o,k)?;}
    for k in o.keys(){if !required.contains(&k.as_str())&&!optional.contains(&k.as_str()){return Err(invalid(format!("unknown field {k}")));}}
    Ok(())
}

#[derive(Debug,Clone)]
pub enum DensityValue{
    Number(f64),Integer(i32),Resource(String),Axis(String),Metric(String),Tiling(String),
    Expression(Box<DensityExpr>),Expressions(Vec<DensityExpr>),Numbers(Vec<f64>),Spline(Box<DensitySpline>),
}
#[derive(Debug,Clone)]
pub struct DensitySpline{pub coordinate:Box<DensityExpr>,pub points:Vec<DensityPoint>}
#[derive(Debug,Clone)]
pub struct DensityPoint{pub location:f64,pub derivative:f64,pub value:SplineValue}
#[derive(Debug,Clone)]
pub enum SplineValue{Constant(f64),Spline(Box<DensitySpline>)}
#[derive(Debug,Clone)]
pub enum DensityExpr{Constant(f64),Reference(String),Node{kind:String,args:BTreeMap<String,DensityValue>}}
const DENSITY_KINDS:[&str;44]=[
    "abs","add","beardifier","blend_alpha","blend_density","blend_offset","cache","ceil","clamp","constant",
    "cube","distance_to_point","div","end_outer_islands","find_top_surface","floor","gradient","half_negative",
    "interpolated","interval_select","lerp","log","max","min","mul","negate","noise","old_blended_noise","pow",
    "quarter_negative","range_choice","reciprocal","round","shift","shift_a","shift_b","sign","slice","spline",
    "sqrt","square","squeeze","sub","truncate"
];
impl DensitySpline{
    fn parse(v:&Value,depth:usize,observed:&mut BTreeSet<String>)->AssetResult<Self>{
        checked(depth<=128,"density spline nesting")?;
        let o=object(v)?;keys(o,&["coordinate","points"],&[])?;
        let coordinate=Box::new(DensityExpr::parse(get(o,"coordinate")?,depth+1,observed)?);
        let mut points=Vec::new();
        for p in arr(get(o,"points")?)?{
            let p=object(p)?;keys(p,&["derivative","location","value"],&[])?;
            let location=num(get(p,"location")?)?;
            if points.last().is_some_and(|prev:&DensityPoint|prev.location>=location){return Err(invalid("spline locations not strictly increasing"));}
            let v=get(p,"value")?;
            let value=if v.is_number(){SplineValue::Constant(num(v)?)}else{SplineValue::Spline(Box::new(Self::parse(v,depth+1,observed)?))};
            points.push(DensityPoint{location,derivative:num(get(p,"derivative")?)?,value});
        }
        checked(!points.is_empty(),"empty density spline")?;
        Ok(Self{coordinate,points})
    }
}
impl DensityExpr{
    fn parse(v:&Value,depth:usize,observed:&mut BTreeSet<String>)->AssetResult<Self>{
        checked(depth<=128,"density expression nesting")?;
        if v.is_number(){return Ok(Self::Constant(num(v)?));}
        if v.is_string(){return Ok(Self::Reference(id(v)?));}
        let o=object(v)?;let full=id(get(o,"type")?)?;
        let kind=full.strip_prefix("minecraft:").ok_or_else(||invalid("density node namespace"))?;
        checked(DENSITY_KINDS.contains(&kind),"unknown density node type")?;
        observed.insert(full.clone());
        // 26.3 densityfunction generator/op MapCodecs, including the unused
        // round/constant/pow variants, discovered from pinned javap.
        // No arbitrary node-count cap: bounded bytes and nesting only.
        type DensityFields = (&'static [&'static str], &'static [&'static str], &'static [&'static str],
            &'static [&'static str], &'static [&'static str], &'static [&'static str], &'static [&'static str],
            &'static [&'static str], &'static [&'static str], &'static [&'static str], bool);
        let (expression,number,integer,resource,axis,metric,expr_list,num_list,optional_expr,optional_number,spline):
            DensityFields=match kind{
            "beardifier"|"blend_alpha"|"blend_offset"|"end_outer_islands" => (&[],&[],&[],&[],&[],&[],&[],&[],&[],&[],false),
            "abs"|"blend_density"|"cache"|"cube"|"half_negative"|"log"|"negate"|"quarter_negative"|"reciprocal"|"sign"|"sqrt"|"square"|"squeeze" => (&["input"],&[],&[],&[],&[],&[],&[],&[],&[],&[],false),
            "add"|"div"|"max"|"min"|"mul"|"sub"=>(&["left","right"],&[],&[],&[],&[],&[],&[],&[],&[],&[],false),
            "pow"=>(&["base","exponent"],&[],&[],&[],&[],&[],&[],&[],&[],&[],false),
            "constant"=>(&[],&["value"],&[],&[],&[],&[],&[],&[],&[],&[],false),
            "ceil"|"floor"|"round"|"truncate"=>(&["input"],&[],&[],&[],&[],&[],&[],&[],&["multiple"],&[],false),
            "clamp"=>(&["input"],&["min","max"],&[],&[],&[],&[],&[],&[],&[],&[],false),
            "distance_to_point"=>(&[],&[],&[],&[],&[],&["metric"],&[],&["point"],&[],&[],false),
            "find_top_surface"=>(&["density","upper_bound"],&[],&["cell_height","lower_bound"],&[],&[],&[],&[],&[],&[],&[],false),
            "gradient"=>(&[],&["from_value","to_value"],&["from_coordinate","to_coordinate"],&[],&["axis"],&[],&[],&[],&[],&[],false),
            "interpolated"=>(&["input"],&[],&["cell_size_xz","cell_size_y"],&[],&[],&[],&[],&[],&[],&[],false),
            "interval_select"=>(&["input"],&[],&[],&[],&[],&[],&["functions"],&["thresholds"],&[],&[],false),
            "lerp"=>(&["alpha","first","second"],&[],&[],&[],&[],&[],&[],&[],&[],&[],false),
            "noise"=>(&[],&["xz_scale","y_scale"],&[],&["noise"],&[],&[],&[],&[],&["shift_x","shift_y","shift_z"],&[],false),
            "old_blended_noise"=>(&[],&["smear_scale_multiplier","xz_factor","xz_scale","y_factor","y_scale"],&[],&[],&[],&[],&[],&[],&[],&[],false),
            "range_choice"=>(&["input","when_in_range","when_out_of_range"],&["max_exclusive","min_inclusive"],&[],&[],&[],&[],&[],&[],&[],&[],false),
            "shift"|"shift_a"|"shift_b"=>(&[],&[],&[],&["noise"],&[],&[],&[],&[],&[],&[],false),
            "slice"=>(&["input"],&[],&["coordinate"],&[],&["axis"],&[],&[],&[],&[],&[],false),
            "spline"=>(&[],&[],&[],&[],&[],&[],&[],&[],&[],&[],true),
            _=>return Err(invalid("unimplemented density node schema")),
        };
        let mut required=vec!["type"];
        for a in [expression,number,integer,resource,axis,metric,expr_list,num_list]{required.extend_from_slice(a);}
        if spline{required.push("spline");}
        let mut optional=optional_expr.to_vec();optional.extend_from_slice(optional_number); if kind=="gradient"{optional.push("tiling");}
        keys(o,&required,&optional)?;
        let mut args=BTreeMap::new(); if kind=="gradient" && let Some(v)=o.get("tiling"){let s=string(v)?;checked(matches!(s.as_str(),"clamp_to_edge"|"repeat"|"mirrored_repeat"),"density tiling")?;args.insert("tiling".into(),DensityValue::Tiling(s));}
        for k in expression.iter().chain(optional_expr){
            if let Some(v)=o.get(*k){args.insert((*k).into(),DensityValue::Expression(Box::new(Self::parse(v,depth+1,observed)?)));}
        }
        for k in number.iter().chain(optional_number){
            if let Some(v)=o.get(*k){args.insert((*k).into(),DensityValue::Number(num(v)?));}
        }
        for &k in integer{args.insert(k.into(),DensityValue::Integer(int(get(o,k)?)?));}
        for &k in resource{args.insert(k.into(),DensityValue::Resource(id(get(o,k)?)?));}
        for &k in axis{let s=string(get(o,k)?)?;checked(matches!(s.as_str(),"x"|"y"|"z"),"density axis")?;args.insert(k.into(),DensityValue::Axis(s));}
        for &k in metric{let s=string(get(o,k)?)?;checked(matches!(s.as_str(),"euclidean"|"euclidean_squared"|"manhattan"|"chebyshev"),"density distance metric")?;args.insert(k.into(),DensityValue::Metric(s));}
        for &k in expr_list{
            let a=arr(get(o,k)?)?.iter().map(|v|Self::parse(v,depth+1,observed)).collect::<AssetResult<Vec<_>>>()?;
            args.insert(k.into(),DensityValue::Expressions(a));
        }
        for &k in num_list{
            let a=arr(get(o,k)?)?.iter().map(num).collect::<AssetResult<Vec<_>>>()?;
            args.insert(k.into(),DensityValue::Numbers(a));
        }
        if spline{args.insert("spline".into(),DensityValue::Spline(Box::new(DensitySpline::parse(get(o,"spline")?,depth+1,observed)?)));}
        if kind=="distance_to_point"{checked(matches!(args.get("point"),Some(DensityValue::Numbers(v)) if v.len()==3),"density distance point length")?;}
        if kind=="interval_select" && let (Some(DensityValue::Numbers(t)),Some(DensityValue::Expressions(f)))=(args.get("thresholds"),args.get("functions")){
            checked(t.windows(2).all(|w|w[0]<w[1])&&f.len()==t.len()+1,"density interval count/order")?;
        }
        Ok(Self::Node{kind:full,args})
    }
    fn verify_refs(&self,densities:&BTreeSet<String>,noises:&BTreeSet<String>)->AssetResult<()>{
        match self{
            Self::Constant(_)=>Ok(()),
            Self::Reference(id)=>if densities.contains(id){Ok(())}else{Err(invalid(format!("missing density reference {id}")))},
            Self::Node{args,..}=>{
                for (k,v) in args{
                    match v{
                        DensityValue::Expression(v)=>v.verify_refs(densities,noises)?,
                        DensityValue::Expressions(v)=>for x in v{x.verify_refs(densities,noises)?;},
                        DensityValue::Spline(v)=>v.verify_refs(densities,noises)?,
                        DensityValue::Resource(id) if k=="noise"&&!noises.contains(id)=>return Err(invalid(format!("missing noise reference {id}"))),
                        _=>{},
                    }
                }Ok(())
            }
        }
    }
}
impl DensitySpline{
    fn verify_refs(&self,d:&BTreeSet<String>,n:&BTreeSet<String>)->AssetResult<()>{
        self.coordinate.verify_refs(d,n)?;
        for point in &self.points{if let SplineValue::Spline(v)=&point.value{v.verify_refs(d,n)?;}}
        Ok(())
    }
}
#[derive(Debug,Clone)]
pub struct NoiseParameters{pub base_octave:i32,pub base_amplitude:f64,pub octave_count:Option<i32>,pub amplitude_modifiers:Option<Vec<f64>>}
impl NoiseParameters{
    fn parse(v:&Value)->AssetResult<Self>{
        let o=object(v)?;keys(o,&["base_octave","base_amplitude"],&["octave_count","amplitude_modifiers"])?;
        let octave_count=o.get("octave_count").map(int).transpose()?;
        if let Some(n)=octave_count{checked(n>0,"noise octave count")?;}
        let amplitude_modifiers=o.get("amplitude_modifiers").map(|v|arr(v)?.iter().map(num).collect::<AssetResult<Vec<_>>>()).transpose()?;
        Ok(Self{base_octave:int(get(o,"base_octave")?)?,base_amplitude:num(get(o,"base_amplitude")?)?,octave_count,amplitude_modifiers})
    }
}
#[derive(Debug,Clone)]
pub struct NoiseSettings{
    pub default_block:u32,pub default_fluid:u32,pub min_y:i32,pub height:i32,pub sea_level:i32,
    pub router:BTreeMap<String,DensityExpr>,pub aquifers:Option<BTreeMap<String,DensityExpr>>,
    pub debug_functions:Vec<(String,DensityExpr)>,pub disable_mob_generation:bool,pub legacy_random_source:bool,
    pub material_rule:Value,pub spawn_target:Vec<Value>,
}
fn json_default_state(v:&Value,states:&BlockStateTransforms)->AssetResult<u32>{
    let name=id(v)?;
    let raw=arrow_protocol::generated::blocks::default_state_id(&name).ok_or_else(||invalid(format!("unknown block {name}")))?;
    let raw=u32::try_from(raw).map_err(|_|invalid("bad default state id"))?;
    checked(states.describe(raw).is_some_and(|s|s.name==name),"default state report mismatch")?;Ok(raw)
}
fn density_map(v:&Value,observed:&mut BTreeSet<String>)->AssetResult<BTreeMap<String,DensityExpr>>{
    object(v)?.iter().map(|(k,v)|Ok((k.clone(),DensityExpr::parse(v,0,observed)?))).collect()
}
impl NoiseSettings{
    fn parse(v:&Value,states:&BlockStateTransforms,observed:&mut BTreeSet<String>)->AssetResult<Self>{
        let o=object(v)?;keys(o,&["debug_functions","default_block","default_fluid","disable_mob_generation","legacy_random_source","material_rule","noise","noise_router","sea_level","spawn_target"],&["aquifers"])?;
        let shape=object(get(o,"noise")?)?;keys(shape,&["min_y","height"],&[])?;
        let height=int(get(shape,"height")?)?;let min_y=int(get(shape,"min_y")?)?;
        checked(height>0&&height%16==0&&min_y%16==0,"noise vertical shape")?;
        let router=density_map(get(o,"noise_router")?,observed)?;
        let aquifers=o.get("aquifers").map(|v|density_map(v,observed)).transpose()?;
        let debug_functions=arr(get(o,"debug_functions")?)?.iter().map(|v|{
            let x=object(v)?;keys(x,&["label","function"],&[])?;
            Ok((string(get(x,"label")?)?,DensityExpr::parse(get(x,"function")?,0,observed)?))
        }).collect::<AssetResult<Vec<_>>>()?;
        Ok(Self{default_block:json_default_state(get(o,"default_block")?,states)?,default_fluid:json_default_state(get(o,"default_fluid")?,states)?,min_y,height,sea_level:int(get(o,"sea_level")?)?,router,aquifers,debug_functions,
            disable_mob_generation:boolean(get(o,"disable_mob_generation")?)?,legacy_random_source:boolean(get(o,"legacy_random_source")?)?,
            material_rule:get(o,"material_rule")?.clone(),spawn_target:arr(get(o,"spawn_target")?)?.to_vec()})
    }
}

#[derive(Debug,Clone)]
pub enum HolderSet{Tag(String),Ids(Vec<String>)}
fn holder_set(v:&Value)->AssetResult<HolderSet>{
    if let Some(s)=v.as_str(){
        let k=id(v)?;if s.starts_with('#'){Ok(HolderSet::Tag(k))}else{Ok(HolderSet::Ids(vec![k]))}
    }else{Ok(HolderSet::Ids(arr(v)?.iter().map(id).collect::<AssetResult<_>>()?))}
}
#[derive(Debug,Clone)]
pub struct BiomeDefinition{pub temperature:f64,pub downfall:f64,pub has_precipitation:bool,pub attributes:Value,pub effects:Value,pub carvers:HolderSet,pub features:Vec<HolderSet>,pub temperature_modifier:Option<String>}
impl BiomeDefinition{
    fn parse(v:&Value)->AssetResult<Self>{
        let o=object(v)?;keys(o,&["temperature","downfall","has_precipitation","attributes","effects","carvers","features"],&["temperature_modifier"])?;
        object(get(o,"attributes")?)?;object(get(o,"effects")?)?;
        Ok(Self{temperature:num(get(o,"temperature")?)?,downfall:num(get(o,"downfall")?)?,has_precipitation:boolean(get(o,"has_precipitation")?)?,
            attributes:get(o,"attributes")?.clone(),effects:get(o,"effects")?.clone(),carvers:holder_set(get(o,"carvers")?)?,
            features:arr(get(o,"features")?)?.iter().map(holder_set).collect::<AssetResult<_>>()?,temperature_modifier:o.get("temperature_modifier").map(string).transpose()?})
    }
}
#[derive(Debug,Clone)]
pub struct StructureDefinition{pub kind:String,pub biomes:HolderSet,pub step:String,pub spawn_overrides:Value,pub parameters:BTreeMap<String,Value>}
impl StructureDefinition{
    fn parse(v:&Value,kinds:&BTreeSet<String>)->AssetResult<Self>{
        let o=object(v)?;let kind=id(get(o,"type")?)?;checked(kinds.contains(&kind),"unknown structure kind")?;
        let biomes=holder_set(get(o,"biomes")?)?;let step=string(get(o,"step")?)?;object(get(o,"spawn_overrides")?)?;
        let parameters=o.iter().filter(|(k,_)|!["type","biomes","step","spawn_overrides"].contains(&k.as_str())).map(|(k,v)|(k.clone(),v.clone())).collect();
        if kind=="minecraft:jigsaw"{id(get(o,"start_pool")?)?;int(get(o,"size")?)?;get(o,"start_height")?;}
        Ok(Self{kind,biomes,step,spawn_overrides:get(o,"spawn_overrides")?.clone(),parameters})
    }
}
#[derive(Debug,Clone)]
pub enum StructurePlacement{
    RandomSpread{spacing:i32,separation:i32,salt:i32,extras:BTreeMap<String,Value>},
    ConcentricRings{distance:i32,spread:i32,count:i32,salt:i32,preferred_biomes:HolderSet},
}
#[derive(Debug,Clone)]
pub struct StructureSet{pub structures:Vec<(String,i32)>,pub placement:StructurePlacement}
impl StructureSet{
    fn parse(v:&Value)->AssetResult<Self>{
        let o=object(v)?;keys(o,&["structures","placement"],&[])?;
        let structures=arr(get(o,"structures")?)?.iter().map(|v|{
            let x=object(v)?;keys(x,&["structure","weight"],&[])?;let weight=int(get(x,"weight")?)?;checked(weight>0,"structure weight")?;
            Ok((id(get(x,"structure")?)?,weight))
        }).collect::<AssetResult<Vec<_>>>()?;
        checked(!structures.is_empty(),"empty structure set")?;
        let p=object(get(o,"placement")?)?;let salt=int(get(p,"salt")?)?;
        let placement=match strv(get(p,"type")?)?{
            "minecraft:random_spread"=>{
                keys(p,&["type","spacing","separation","salt"],&["frequency","frequency_reduction_method","spread_type","locate_offset","exclusion_zone"])?;
                let spacing=int(get(p,"spacing")?)?;let separation=int(get(p,"separation")?)?;
                checked(spacing>separation&&separation>=0,"bad spacing/separation")?;
                if let Some(f)=p.get("frequency"){checked((0.0..=1.0).contains(&num(f)?),"bad placement frequency")?;}
                let extras=p.iter().filter(|(k,_)|!["type","spacing","separation","salt"].contains(&k.as_str())).map(|(k,v)|(k.clone(),v.clone())).collect();
                StructurePlacement::RandomSpread{spacing,separation,salt,extras}
            },
            "minecraft:concentric_rings"=>{
                keys(p,&["type","distance","spread","count","salt","preferred_biomes"],&[])?;
                let distance=int(get(p,"distance")?)?;let spread=int(get(p,"spread")?)?;let count=int(get(p,"count")?)?;
                checked(distance>0&&spread>0&&count>0,"bad concentric placement")?;
                StructurePlacement::ConcentricRings{distance,spread,count,salt,preferred_biomes:holder_set(get(p,"preferred_biomes")?)?}
            },other=>return Err(invalid(format!("unknown structure placement {other}"))),
        };
        Ok(Self{structures,placement})
    }
}

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum PoolProjection{Rigid,TerrainMatching}
fn projection(v:&Value)->AssetResult<PoolProjection>{match strv(v)?{"rigid"=>Ok(PoolProjection::Rigid),"terrain_matching"=>Ok(PoolProjection::TerrainMatching),_=>Err(invalid("unknown pool projection"))}}
#[derive(Debug,Clone)]
pub enum PoolElement{
    Empty,Single{legacy:bool,location:String,processors:ProcessorBinding,projection:PoolProjection},
    Feature{feature:String,projection:PoolProjection},
    List{elements:Vec<PoolElement>,projection:PoolProjection},
}
#[derive(Debug,Clone)]
pub enum ProcessorBinding{Reference(String),Inline(ProcessorList)}
#[derive(Debug,Clone)]
pub struct ProcessorNode{pub kind:String,pub parameters:BTreeMap<String,Value>}
#[derive(Debug,Clone)]
pub struct ProcessorList{pub processors:Vec<ProcessorNode>}
impl ProcessorList{
    fn parse(v:&Value,kinds:&BTreeSet<String>)->AssetResult<Self>{
        let o=object(v)?;keys(o,&["processors"],&[])?;
        let processors=arr(get(o,"processors")?)?.iter().map(|v|{
            let p=object(v)?;let kind=id(get(p,"processor_type")?)?;checked(kinds.contains(&kind),"unknown structure processor")?;
            Ok(ProcessorNode{kind,parameters:p.iter().filter(|(k,_)|k.as_str()!="processor_type").map(|(k,v)|(k.clone(),v.clone())).collect()})
        }).collect::<AssetResult<_>>()?;
        Ok(Self{processors})
    }
}
impl PoolElement{
    fn parse(v:&Value,kinds:&BTreeSet<String>,depth:usize)->AssetResult<Self>{
        checked(depth<=128,"pool nesting")?;let o=object(v)?;
        Ok(match strv(get(o,"element_type")?)?{
            "minecraft:empty_pool_element"=>{keys(o,&["element_type"],&[])?;Self::Empty},
            k@("minecraft:single_pool_element"|"minecraft:legacy_single_pool_element")=>{
                keys(o,&["element_type","location","processors","projection"],&[])?;
                let p=get(o,"processors")?;
                Self::Single{legacy:k=="minecraft:legacy_single_pool_element",location:id(get(o,"location")?)?,
                    processors:if p.is_string(){ProcessorBinding::Reference(id(p)?)}else{ProcessorBinding::Inline(ProcessorList::parse(p,kinds)?)},projection:projection(get(o,"projection")?)?}
            },
            "minecraft:feature_pool_element"=>{keys(o,&["element_type","feature","projection"],&[])?;Self::Feature{feature:id(get(o,"feature")?)?,projection:projection(get(o,"projection")?)?}},
            "minecraft:list_pool_element"=>{keys(o,&["element_type","elements","projection"],&[])?;Self::List{
                elements:arr(get(o,"elements")?)?.iter().map(|v|Self::parse(v,kinds,depth+1)).collect::<AssetResult<_>>()?,projection:projection(get(o,"projection")?)?}},
            k=>return Err(invalid(format!("unknown pool element {k}"))),
        })
    }
}
#[derive(Debug,Clone)]
pub struct TemplatePool{pub fallback:String,pub elements:Vec<(i32,PoolElement)>}
impl TemplatePool{
    fn parse(v:&Value,kinds:&BTreeSet<String>)->AssetResult<Self>{
        let o=object(v)?;keys(o,&["fallback","elements"],&[])?;
        let elements=arr(get(o,"elements")?)?.iter().map(|v|{
            let x=object(v)?;keys(x,&["element","weight"],&[])?;let n=int(get(x,"weight")?)?;checked(n>0,"pool weight")?;
            Ok((n,PoolElement::parse(get(x,"element")?,kinds,0)?))
        }).collect::<AssetResult<_>>()?;
        Ok(Self{fallback:id(get(o,"fallback")?)?,elements})
    }
}
#[derive(Debug,Clone)]
pub struct CarverDefinition{pub kind:String,pub probability:f64,pub parameters:BTreeMap<String,Value>}
impl CarverDefinition{
    fn parse(v:&Value)->AssetResult<Self>{
        let o=object(v)?;let kind=id(get(o,"type")?)?;
        checked(matches!(kind.as_str(),"minecraft:cave"|"minecraft:canyon"),"unknown carver kind")?;
        let probability=num(get(o,"probability")?)?;checked((0.0..=1.0).contains(&probability),"carver probability")?;
        object(get(o,"y")?)?;
        Ok(Self{kind,probability,parameters:o.iter().filter(|(k,_)|!["type","probability"].contains(&k.as_str())).map(|(k,v)|(k.clone(),v.clone())).collect()})
    }
}
#[derive(Debug,Clone,Copy,PartialEq)]
pub struct ClimateRange{pub min:f64,pub max:f64}
fn climate_range(v:&Value)->AssetResult<ClimateRange>{
    let (min,max)=if v.is_number(){let n=num(v)?;(n,n)}else{let a=arr(v)?;checked(a.len()==2,"climate range arity")?;(num(&a[0])?,num(&a[1])?)};
    checked(min<=max,"inverted climate range")?;Ok(ClimateRange{min,max})
}
#[derive(Debug,Clone)]
pub struct BiomeParameter{pub biome:String,pub temperature:ClimateRange,pub humidity:ClimateRange,pub continentalness:ClimateRange,pub erosion:ClimateRange,pub depth:ClimateRange,pub weirdness:ClimateRange,pub offset:f64}
fn biome_parameters(bytes:&[u8])->AssetResult<Vec<BiomeParameter>>{
    let v:Value=serde_json::from_slice(bytes)?;let o=object(&v)?;keys(o,&["biomes"],&[])?;
    arr(get(o,"biomes")?)?.iter().map(|v|{
        let x=object(v)?;keys(x,&["biome","parameters"],&[])?;
        let p=object(get(x,"parameters")?)?;keys(p,&["temperature","humidity","continentalness","erosion","depth","weirdness","offset"],&[])?;
        Ok(BiomeParameter{biome:id(get(x,"biome")?)?,temperature:climate_range(get(p,"temperature")?)?,humidity:climate_range(get(p,"humidity")?)?,
            continentalness:climate_range(get(p,"continentalness")?)?,erosion:climate_range(get(p,"erosion")?)?,depth:climate_range(get(p,"depth")?)?,weirdness:climate_range(get(p,"weirdness")?)?,offset:num(get(p,"offset")?)?})
    }).collect()
}

const WORLDGEN_COUNTS:[(&str,usize);17]=[("placed_feature",273),("template_pool",245),("feature",240),("biome",67),("noise",64),("density_function",55),("structure",52),("material_rule",42),("processor_list",40),("structure_set",21),("flat_level_generator_preset",9),("block_state_provider",8),("material_condition",8),("noise_settings",7),("world_preset",7),("carver",4),("multi_noise_biome_source_parameter_list",2)];
fn registry_keys(reg:&Value,key:&str)->AssetResult<BTreeSet<String>>{
    Ok(object(get(object(get(object(reg)?,key)?)?,"entries")?)?.keys().cloned().collect())
}
fn validate_types(v:&Value,known:&BTreeSet<String>)->AssetResult<()>{
    match v{
        Value::Object(o)=>for(k,v)in o{
            if matches!(k.as_str(),"type"|"processor_type"|"predicate_type"|"element_type") && let Some(s)=v.as_str() && !known.contains(s){
                return Err(invalid(format!("unknown JSON type {s}")));
            }
            validate_types(v,known)?;
        },
        Value::Array(a)=>for v in a{validate_types(v,known)?;},
        _=>{},
    }Ok(())
}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct AssetCounts{pub structures:usize,pub placed_blocks:usize,pub multi_palette_templates:usize,pub templates_with_entities:usize,pub entities:usize,pub block_entities:usize,pub worldgen_json:usize,pub biome_parameters:usize,pub block_states:usize}
/// Resolves the pinned server archive's actual registry tag lists recursively.
/// Unknown required IDs, missing referenced tags and cycles fail closed.
fn resolved_registry_tags(archive:&ZipArchive<'_>,prefix:&str,valid:&BTreeSet<String>)->AssetResult<BTreeMap<String,BTreeSet<String>>>{
    let mut raw=BTreeMap::new();
    for name in archive.entries.keys(){
        if let Some(path)=name.strip_prefix(prefix).and_then(|v|v.strip_suffix(".json")){
            let key=format!("minecraft:{path}");
            let v:Value=serde_json::from_slice(&archive.member(name,4*MIB)?)?;
            let o=object(&v)?;keys(o,&["values"],&["replace"])?;
            if let Some(flag)=o.get("replace"){boolean(flag)?;}
            let entries=arr(get(o,"values")?)?.iter().map(id).collect::<AssetResult<Vec<_>>>()?;
            checked(raw.insert(key,entries).is_none(),"duplicate tag JSON")?;
        }
    }
    fn resolve(name:&str,raw:&BTreeMap<String,Vec<String>>,valid:&BTreeSet<String>,out:&mut BTreeMap<String,BTreeSet<String>>,visiting:&mut BTreeSet<String>)->AssetResult<BTreeSet<String>>{
        if let Some(found)=out.get(name){return Ok(found.clone());}
        checked(visiting.insert(name.to_owned()),"cyclic tag reference")?;
        let list=raw.get(name).ok_or_else(||invalid(format!("missing tag {name}")))?;
        let mut members=BTreeSet::new();
        for entry in list{
            if let Some(tag)=entry.strip_prefix('#'){members.extend(resolve(tag,raw,valid,out,visiting)?);}
            else{if !valid.contains(entry){return Err(invalid(format!("tag {name} contains unknown registry ID {entry}")));}members.insert(entry.clone());}
        }
        visiting.remove(name);out.insert(name.to_owned(),members.clone());Ok(members)
    }
    let mut resolved=BTreeMap::new();let mut visiting=BTreeSet::new();
    for name in raw.keys(){resolve(name,&raw,valid,&mut resolved,&mut visiting)?;}
    Ok(resolved)
}
#[derive(Debug)]
pub struct WorldgenAssets{
    pub transforms:Arc<BlockStateTransforms>,
    pub templates:TemplateStore,
    pub block_tags:BTreeMap<String,BTreeSet<String>>,
    pub biome_tags:BTreeMap<String,BTreeSet<String>>,
    /// Lossless parsed JSON, all 17 official registry directories; typed
    /// semantic views for P0 registries below retain selected fields.
    pub registries:BTreeMap<String,BTreeMap<String,Value>>,
    pub densities:BTreeMap<String,DensityExpr>,pub density_types_registered:BTreeSet<String>,pub density_types_observed:BTreeSet<String>,
    pub noises:BTreeMap<String,NoiseParameters>,pub noise_settings:BTreeMap<String,NoiseSettings>,
    pub biomes:BTreeMap<String,BiomeDefinition>,pub structures:BTreeMap<String,StructureDefinition>,
    pub structure_sets:BTreeMap<String,StructureSet>,pub pools:BTreeMap<String,TemplatePool>,
    pub processors:BTreeMap<String,ProcessorList>,pub carvers:BTreeMap<String,CarverDefinition>,
    pub biome_parameters:Vec<BiomeParameter>,
    /// Official vanilla template_pool references whose `.nbt` does not exist in `server.jar`
    /// (currently the single Mojang MC-252042 typo in `ancient_city/walls/no_corners`).
    pub unresolved_pool_templates:BTreeSet<(String,String)>,
    pub counts:AssetCounts,
}
impl WorldgenAssets{
    pub fn load(server_jar:&Path,reports_dir:&Path)->AssetResult<Self>{
        let outer=read_bounded(server_jar,128*MIB)?;pinned(&outer,OUTER,"outer server.jar")?;
        let outer=ZipArchive::open(&outer)?;
        let inner=outer.member("META-INF/versions/26.3/server-26.3.jar",64*MIB)?;
        pinned(&inner,INNER,"inner server-26.3.jar")?;
        let archive=ZipArchive::open(&inner)?;
        let blocks=read_bounded(&reports_dir.join("blocks.json"),16*MIB)?;pinned(&blocks,BLOCKS,"blocks.json")?;
        let transforms=Arc::new(BlockStateTransforms::from_report(&blocks)?);
        let report=read_bounded(&reports_dir.join("registries.json"),4*MIB)?;pinned(&report,REGISTRIES,"registries.json")?;
        let report:Value=serde_json::from_slice(&report)?;
        let density_types_registered=registry_keys(&report,"minecraft:worldgen/density_function_type")?;
        checked(density_types_registered==DENSITY_KINDS.iter().map(|k|format!("minecraft:{k}")).collect(),"density registered type mismatch")?;
        let structure_kinds=registry_keys(&report,"minecraft:worldgen/structure_type")?;
        let processor_kinds=registry_keys(&report,"minecraft:worldgen/structure_processor")?;
        let mut known_types=BTreeSet::new();
        for v in object(&report)?.values(){if let Some(entries)=v.get("entries"){known_types.extend(object(entries)?.keys().cloned());}}
        let mut templates=BTreeMap::new();let mut template_planning=BTreeMap::new();let mut native_payload_blocks=BTreeSet::new();
        let mut placed_blocks=0usize;
        let mut multi_palette_templates=0usize;
        let mut templates_with_entities=0usize;
        let mut entities=0usize;
        let mut block_entities=0usize;
        let mut registries:BTreeMap<String,BTreeMap<String,Value>>=BTreeMap::new();
        for name in archive.entries.keys(){
            if let Some(s)=name.strip_prefix("data/minecraft/dimension_type/").and_then(|s|s.strip_suffix(".json")){
                known_types.insert(format!("minecraft:{s}"));
            }
        }
        for name in archive.entries.keys(){
            if let Some(s)=name.strip_prefix("data/minecraft/structure/").and_then(|s|s.strip_suffix(".nbt")){
                let raw=archive.member(name,4*MIB)?;
                let template=StructureTemplate::parse(raw,&transforms).map_err(|e|invalid(format!("{name}: {e}")))?;
                placed_blocks += template.blocks.len();
                multi_palette_templates += usize::from(template.palettes.len()>1);
                templates_with_entities += usize::from(!template.entities.is_empty());
                entities += template.entities.len();
                block_entities += template.blocks.iter().filter(|b|b.block_entity.is_some()).count();
                for palette in &template.palettes{
                    for block in template.blocks.iter().filter(|b|b.block_entity.is_some()){
                        let state=*palette.get(block.palette_index).ok_or_else(||invalid("payload palette state absent"))?;
                        let desc=transforms.describe(state).ok_or_else(||invalid("payload block state absent"))?;
                        native_payload_blocks.insert(desc.name.clone());
                    }
                }
                let key=format!("minecraft:{s}");
                if template_planning.insert(key.clone(),TemplatePlanningData::from_template(&template,&transforms)?).is_some(){
                    return Err(invalid("duplicate template planning key"));
                }
                if templates.insert(key,template.compressed_nbt).is_some(){return Err(invalid("duplicate template"));}
            }else if let Some(s)=name.strip_prefix("data/minecraft/worldgen/").and_then(|s|s.strip_suffix(".json")){
                let (registry,path)=s.split_once('/').ok_or_else(||invalid("invalid worldgen path"))?;
                checked(WORLDGEN_COUNTS.iter().any(|(k,_)|*k==registry),"unknown worldgen registry")?;
                let raw=archive.member(name,4*MIB)?;let json:Value=serde_json::from_slice(&raw)?;
                validate_types(&json,&known_types).map_err(|e|invalid(format!("{name}: {e}")))?;
                if registries.entry(registry.to_owned()).or_default().insert(format!("minecraft:{path}"),json).is_some(){return Err(invalid("duplicate worldgen file"));}
            }
        }
        for (registry,expected) in WORLDGEN_COUNTS{
            let actual=registries.get(registry).map_or(0,BTreeMap::len);
            if actual!=expected{return Err(invalid(format!("{registry} count {actual}, expected {expected}")));}
        }
        let get_reg=|name:&str|registries.get(name).ok_or_else(||invalid(format!("missing registry {name}")));
        let mut density_types_observed=BTreeSet::new();
        let densities=get_reg("density_function")?.iter().map(|(id,v)|Ok((id.clone(),DensityExpr::parse(v,0,&mut density_types_observed).map_err(|e|invalid(format!("{id}: {e}")))?))).collect::<AssetResult<BTreeMap<_,_>>>()?;
        let noises=get_reg("noise")?.iter().map(|(id,v)|Ok((id.clone(),NoiseParameters::parse(v)?))).collect::<AssetResult<BTreeMap<_,_>>>()?;
        let noise_settings=get_reg("noise_settings")?.iter().map(|(id,v)|Ok((id.clone(),NoiseSettings::parse(v,&transforms,&mut density_types_observed).map_err(|e|invalid(format!("{id}: {e}")))?))).collect::<AssetResult<BTreeMap<_,_>>>()?;
        let dkeys=densities.keys().cloned().collect();let nkeys=noises.keys().cloned().collect();
        for v in densities.values(){v.verify_refs(&dkeys,&nkeys)?;}
        for v in noise_settings.values(){
            for e in v.router.values().chain(v.aquifers.iter().flat_map(|x|x.values())).chain(v.debug_functions.iter().map(|(_,x)|x)){e.verify_refs(&dkeys,&nkeys)?;}
        }
        let biomes=get_reg("biome")?.iter().map(|(id,v)|Ok((id.clone(),BiomeDefinition::parse(v).map_err(|e|invalid(format!("{id}: {e}")))?))).collect::<AssetResult<BTreeMap<_,_>>>()?;
        let block_ids=registry_keys(&report,"minecraft:block")?;
        let biome_ids=biomes.keys().cloned().collect();
        let block_tags=resolved_registry_tags(&archive,"data/minecraft/tags/block/",&block_ids)?;
        let biome_tags=resolved_registry_tags(&archive,"data/minecraft/tags/worldgen/biome/",&biome_ids)?;
        checked(block_tags.contains_key("minecraft:uncarvable"),"missing official UNCARVABLE block tag")?;
        let structures=get_reg("structure")?.iter().map(|(id,v)|Ok((id.clone(),StructureDefinition::parse(v,&structure_kinds)?))).collect::<AssetResult<BTreeMap<_,_>>>()?;
        let structure_sets=get_reg("structure_set")?.iter().map(|(id,v)|Ok((id.clone(),StructureSet::parse(v)?))).collect::<AssetResult<BTreeMap<_,_>>>()?;
        for set in structure_sets.values(){for (key,_) in &set.structures{if !structures.contains_key(key){return Err(invalid(format!("missing structure {key}")));}}}
        let pools=get_reg("template_pool")?.iter().map(|(id,v)|Ok((id.clone(),TemplatePool::parse(v,&processor_kinds)?))).collect::<AssetResult<BTreeMap<_,_>>>()?;
        let processors=get_reg("processor_list")?.iter().map(|(id,v)|Ok((id.clone(),ProcessorList::parse(v,&processor_kinds)?))).collect::<AssetResult<BTreeMap<_,_>>>()?;
        // Exact known Mojang vanilla 26.3 asset typo (MC-252042): `ancient_city/walls/no_corners`
        // references `intact_horizontal_wall_stairs_5`, while only `_1..=_4` exist in server-26.3.jar.
        const KNOWN_VANILLA_MISSING_TEMPLATES:[(&str,&str);1]=[
            ("minecraft:ancient_city/walls/no_corners","minecraft:ancient_city/walls/intact_horizontal_wall_stairs_5"),
        ];
        fn validate_element(
            pool_id:&str,
            el:&PoolElement,
            templates:&BTreeMap<String,Vec<u8>>,
            processors:&BTreeMap<String,ProcessorList>,
            features:&BTreeMap<String,Value>,
            unresolved:&mut BTreeSet<(String,String)>,
        )->AssetResult<()>{
            match el{
                PoolElement::Empty=>{},
                PoolElement::Single{location,processors:binding,..}=>{
                    if !templates.contains_key(location){
                        if KNOWN_VANILLA_MISSING_TEMPLATES.contains(&(pool_id,location.as_str())){
                            unresolved.insert((pool_id.to_owned(),location.clone()));
                        }else{
                            return Err(invalid(format!("missing template {location} in pool {pool_id}")));
                        }
                    }
                    if let ProcessorBinding::Reference(key)=binding && !processors.contains_key(key){return Err(invalid(format!("missing processors {key}")));}
                },
                PoolElement::Feature{feature,..}=>if !features.contains_key(feature){return Err(invalid(format!("missing placed feature {feature}")));},
                PoolElement::List{elements,..}=>for e in elements{validate_element(pool_id,e,templates,processors,features,unresolved)?;},
            }Ok(())
        }
        let features=get_reg("placed_feature")?;
        let mut unresolved_pool_templates=BTreeSet::new();
        for (pool_id,pool) in &pools{
            if !pools.contains_key(&pool.fallback){return Err(invalid(format!("missing fallback pool {}",pool.fallback)));}
            for (_,el) in &pool.elements{validate_element(pool_id,el,&templates,&processors,features,&mut unresolved_pool_templates)?;}
        }
        let carvers=get_reg("carver")?.iter().map(|(id,v)|Ok((id.clone(),CarverDefinition::parse(v)?))).collect::<AssetResult<BTreeMap<_,_>>>()?;
        let params=read_bounded(&reports_dir.join("biome_parameters/minecraft/overworld.json"),16*MIB)?;
        pinned(&params,BIOME_PARAMS,"overworld biome_parameters")?;
        let biome_parameters=biome_parameters(&params)?;
        for p in &biome_parameters{if !biomes.contains_key(&p.biome){return Err(invalid(format!("unknown parameter biome {}",p.biome)));}}
        let counts=AssetCounts{structures:templates.len(),placed_blocks,
            multi_palette_templates,templates_with_entities,entities,block_entities,
            worldgen_json:registries.values().map(BTreeMap::len).sum(),biome_parameters:biome_parameters.len(),block_states:transforms.len()};
        let expected=AssetCounts{structures:1511,placed_blocks:1_170_664,multi_palette_templates:20,templates_with_entities:172,entities:288,block_entities:5597,worldgen_json:1144,biome_parameters:7594,block_states:35_723};
        if counts!=expected{return Err(invalid(format!("official asset counts {counts:?}")));}
        let templates=TemplateStore::new(templates,template_planning,native_payload_blocks,Arc::clone(&transforms));
        Ok(Self{transforms,templates,block_tags,biome_tags,registries,densities,density_types_registered,density_types_observed,noises,noise_settings,biomes,structures,structure_sets,pools,processors,carvers,biome_parameters,unresolved_pool_templates,counts})
    }
}


// The world-seed stream is separate from the random stream of a named noise
// and the coordinate-addressed stream of a worldgen operation.
#[derive(Debug, Clone)]
pub struct WorldgenRandom {
    lo: u64,
    hi: u64,
}
#[derive(Debug, Clone, Copy)]
pub struct WorldgenRandomFactory {
    lo: u64,
    hi: u64,
}
impl WorldgenRandom {
    pub fn from_seed(seed: i64) -> Self {
        fn mix(x: u64) -> u64 {
            let x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            let x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
            x ^ (x >> 31)
        }
        let lo = seed as u64 ^ 0x6a09e667f3bcc909;
        Self::from_words(mix(lo), mix(lo.wrapping_add(0x9e3779b97f4a7c15)))
    }
    fn from_words(lo: u64, hi: u64) -> Self {
        if (lo | hi) == 0 {
            Self { lo: 0x9e3779b97f4a7c15, hi: 0x6a09e667f3bcc909 }
        } else { Self { lo, hi } }
    }
    pub fn next_long(&mut self) -> u64 {
        let out = self.lo.wrapping_add(self.hi).rotate_left(17).wrapping_add(self.lo);
        let q = self.hi ^ self.lo;
        self.lo = self.lo.rotate_left(49) ^ q ^ (q << 21);
        self.hi = q.rotate_left(28);
        out
    }
    pub fn next_bounded(&mut self, bound: u32) -> AssetResult<u32> {
        checked(bound > 0 && bound <= i32::MAX as u32, "random bound outside Java positive int")?;
        Ok(self.bounded_nonzero(bound))
    }
    fn bounded_nonzero(&mut self, bound: u32) -> u32 {
        let threshold = bound.wrapping_neg() % bound;
        loop {
            let product = u64::from(self.next_long() as u32) * u64::from(bound);
            if product as u32 >= threshold { return (product >> 32) as u32; }
        }
    }
    pub fn next_float(&mut self) -> f32 {
        (self.next_long() >> 40) as f32 * (1.0 / 16_777_216.0)
    }
    pub fn next_double(&mut self) -> f64 {
        (self.next_long() >> 11) as f64 * (1.0 / 9_007_199_254_740_992.0)
    }
    pub fn fork_positional(&mut self) -> WorldgenRandomFactory {
        WorldgenRandomFactory { lo: self.next_long(), hi: self.next_long() }
    }
}
/// Structure starts use the Java 48-bit LegacyRandomSource stream, not
/// the xoroshiro noise stream. Reuse the existing legacy state transition
/// while keeping the two RNG types distinct at the call site.
#[derive(Debug, Clone)]
pub struct LegacyWorldgenRandom {
    state: u64,
}
impl WorldgenRandom {
    pub fn legacy(seed: i64) -> LegacyWorldgenRandom {
        LegacyWorldgenRandom { state: EndIslandNoise::legacy_state(seed) }
    }
}
impl LegacyWorldgenRandom {
    pub fn set_seed(&mut self, seed: i64) {
        self.state = EndIslandNoise::legacy_state(seed);
    }
    fn bits(&mut self, n: u32) -> u32 {
        EndIslandNoise::legacy_next(&mut self.state, n)
    }
    pub fn next_int(&mut self) -> i32 {
        self.bits(32) as i32
    }
    pub fn next_long(&mut self) -> i64 {
        let hi = i64::from(self.next_int());
        let lo = i64::from(self.next_int());
        (hi << 32).wrapping_add(lo)
    }
    pub fn next_bounded(&mut self, bound: u32) -> AssetResult<u32> {
        checked(bound > 0 && bound <= i32::MAX as u32, "random bound outside Java positive int")?;
        if bound.is_power_of_two() {
            return Ok(((u64::from(bound) * u64::from(self.bits(31))) >> 31) as u32);
        }
        loop {
            let bits = self.bits(31);
            let remainder = bits % bound;
            if (bits.wrapping_sub(remainder).wrapping_add(bound - 1) as i32) >= 0 {
                return Ok(remainder);
            }
        }
    }
    pub fn next_float(&mut self) -> f32 {
        self.bits(24) as f32 * (1.0 / 16_777_216.0)
    }
    pub fn next_double(&mut self) -> f64 {
        let hi = u64::from(self.bits(26));
        let lo = u64::from(self.bits(27));
        ((hi << 27) | lo) as f64 * (1.0 / 9_007_199_254_740_992.0)
    }
    pub fn next_boolean(&mut self) -> bool {
        self.bits(1) != 0
    }
    pub fn set_large_feature_seed(&mut self, world_seed: i64, chunk_x: i32, chunk_z: i32) {
        self.set_seed(world_seed);
        let a = self.next_long();
        let b = self.next_long();
        self.set_seed(i64::from(chunk_x).wrapping_mul(a) ^ i64::from(chunk_z).wrapping_mul(b) ^ world_seed);
    }
    pub fn set_large_feature_with_salt(&mut self, world_seed: i64, chunk_x: i32, chunk_z: i32, salt: i32) {
        self.set_seed(i64::from(chunk_x).wrapping_mul(341_873_128_712)
            .wrapping_add(i64::from(chunk_z).wrapping_mul(132_897_987_541))
            .wrapping_add(world_seed).wrapping_add(i64::from(salt)));
    }
}
impl WorldgenRandomFactory {
    pub fn from_world_seed(seed: i64) -> Self {
        WorldgenRandom::from_seed(seed).fork_positional()
    }
    pub fn from_hash(&self, name: &str) -> WorldgenRandom {
        let [a,b] = worldgen_name_hash(name.as_bytes());
        WorldgenRandom::from_words(self.lo ^ a, self.hi ^ b)
    }
    pub fn at(&self, x: i32, y: i32, z: i32) -> WorldgenRandom {
        // The X product overflows an i32 before extension. The final shift
        // is arithmetic, not unsigned. This matters for distant coordinates.
        let v = i64::from(x.wrapping_mul(3_129_871)) ^ (i64::from(z) * 116_129_781) ^ i64::from(y);
        let h = v.wrapping_mul(v).wrapping_mul(42_317_861).wrapping_add(v.wrapping_mul(11)) >> 16;
        WorldgenRandom::from_words(self.lo ^ h as u64, self.hi)
    }
    pub fn named_factory(&self, name: &str) -> Self {
        self.from_hash(name).fork_positional()
    }
}
/// Shared concrete random implementation for the actual dimension settings.
/// The existing public WorldgenRandomFactory remains the Overworld xoroshiro
/// API; only the dimension-selected compiler/material paths use this enum.
#[derive(Debug,Clone)]
enum DimensionRandom{Xoroshiro(WorldgenRandom),Legacy(u64)}
#[derive(Debug,Clone,Copy)]
enum DimensionRandomFactory{Xoroshiro(WorldgenRandomFactory),Legacy(i64)}
impl DimensionRandom{
    fn legacy(seed:i64)->Self{Self::Legacy(EndIslandNoise::legacy_state(seed))}
    fn legacy_bits(s:&mut u64,bits:u32)->u32{EndIslandNoise::legacy_next(s,bits)}
    fn next_long(&mut self)->u64{
        match self{Self::Xoroshiro(r)=>r.next_long(),Self::Legacy(s)=>{
            let hi=Self::legacy_bits(s,32) as i32;let lo=Self::legacy_bits(s,32) as i32;
            ((i64::from(hi)<<32).wrapping_add(i64::from(lo))) as u64
        }}
    }
    fn next_double(&mut self)->f64{
        match self{Self::Xoroshiro(r)=>r.next_double(),Self::Legacy(s)=>{
            let hi=u64::from(Self::legacy_bits(s,26));let lo=u64::from(Self::legacy_bits(s,27));
            ((hi<<27)|lo) as f64*(1.0/9_007_199_254_740_992.0)
        }}
    }
    fn next_float(&mut self)->f32{
        match self{Self::Xoroshiro(r)=>r.next_float(),Self::Legacy(s)=>Self::legacy_bits(s,24) as f32*(1.0/16_777_216.0)}
    }
    fn bounded_nonzero(&mut self,n:u32)->u32{
        match self{Self::Xoroshiro(r)=>r.bounded_nonzero(n),Self::Legacy(s)=>{
            if n.is_power_of_two(){return ((u64::from(n)*u64::from(Self::legacy_bits(s,31)))>>31) as u32;}
            loop{let a=Self::legacy_bits(s,31);let b=a%n;if (a.wrapping_sub(b).wrapping_add(n-1) as i32)>=0{return b;}}
        }}
    }
    fn fork_positional(&mut self)->DimensionRandomFactory{
        match self{Self::Xoroshiro(r)=>DimensionRandomFactory::Xoroshiro(r.fork_positional()),Self::Legacy(_)=>DimensionRandomFactory::Legacy(self.next_long() as i64)}
    }
    fn consume_legacy_ints(&mut self,count:usize)->AssetResult<()>{
        if let Self::Legacy(s)=self{for _ in 0..count{Self::legacy_bits(s,32);}Ok(())}else{Err(invalid("legacy octave skip requires LegacyRandomSource"))}
    }
}
impl DimensionRandomFactory{
    fn from_world_seed(seed:i64,legacy:bool)->Self{
        if legacy{DimensionRandom::legacy(seed).fork_positional()}else{Self::Xoroshiro(WorldgenRandomFactory::from_world_seed(seed))}
    }
    fn random_for_hash(self,name:&str)->DimensionRandom{
        match self{Self::Xoroshiro(r)=>DimensionRandom::Xoroshiro(r.from_hash(name)),Self::Legacy(seed)=>{
            // Java String.hashCode is the legacy positional identifier
            // hash, not MD5 and not a Rust hash seed.
            let hash=name.encode_utf16().fold(0i32,|h,c|h.wrapping_mul(31).wrapping_add(i32::from(c)));
            DimensionRandom::legacy(i64::from(hash)^seed)
        }}
    }
    fn at(self,x:i32,y:i32,z:i32)->DimensionRandom{
        match self{Self::Xoroshiro(r)=>DimensionRandom::Xoroshiro(r.at(x,y,z)),Self::Legacy(seed)=>{
            let v=i64::from(x.wrapping_mul(3_129_871))^(i64::from(z)*116_129_781)^i64::from(y);
            let hash=v.wrapping_mul(v).wrapping_mul(42_317_861).wrapping_add(v.wrapping_mul(11))>>16;
            DimensionRandom::legacy(hash^seed)
        }}
    }
    fn named_factory(self,name:&str)->Self{self.random_for_hash(name).fork_positional()}
}
// RFC 1321 MD5, exclusively as Minecraft's deterministic non-security
// identifier hash. Digest halves are interpreted as Java big-endian longs.
// arrow-world has no direct MD5 dependency; no Cargo edit is required.
fn worldgen_name_hash(input: &[u8]) -> [u64;2] {
    const K: [u32;64] = [
        0xd76aa478,0xe8c7b756,0x242070db,0xc1bdceee,0xf57c0faf,0x4787c62a,0xa8304613,0xfd469501,
        0x698098d8,0x8b44f7af,0xffff5bb1,0x895cd7be,0x6b901122,0xfd987193,0xa679438e,0x49b40821,
        0xf61e2562,0xc040b340,0x265e5a51,0xe9b6c7aa,0xd62f105d,0x02441453,0xd8a1e681,0xe7d3fbc8,
        0x21e1cde6,0xc33707d6,0xf4d50d87,0x455a14ed,0xa9e3e905,0xfcefa3f8,0x676f02d9,0x8d2a4c8a,
        0xfffa3942,0x8771f681,0x6d9d6122,0xfde5380c,0xa4beea44,0x4bdecfa9,0xf6bb4b60,0xbebfbc70,
        0x289b7ec6,0xeaa127fa,0xd4ef3085,0x04881d05,0xd9d4d039,0xe6db99e5,0x1fa27cf8,0xc4ac5665,
        0xf4292244,0x432aff97,0xab9423a7,0xfc93a039,0x655b59c3,0x8f0ccc92,0xffeff47d,0x85845dd1,
        0x6fa87e4f,0xfe2ce6e0,0xa3014314,0x4e0811a1,0xf7537e82,0xbd3af235,0x2ad7d2bb,0xeb86d391,
    ];
    const SHIFTS: [[u32;4];4] = [[7,12,17,22],[5,9,14,20],[4,11,16,23],[6,10,15,21]];
    fn block(state: &mut [u32;4], bytes: &[u8]) {
        let w: [u32;16] = std::array::from_fn(|i| {
            let n = i*4;
            u32::from_le_bytes([bytes[n],bytes[n+1],bytes[n+2],bytes[n+3]])
        });
        let [mut a,mut b,mut c,mut d]=*state;
        for i in 0..64 {
            let (f,g) = if i<16 {((b & c)|(!b & d),i)}
                else if i<32 {((d & b)|(!d & c),(5*i+1)%16)}
                else if i<48 {(b^c^d,(3*i+5)%16)}
                else {(c^(b|!d),(7*i)%16)};
            let new_b=b.wrapping_add(a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(w[g]).rotate_left(SHIFTS[i/16][i%4]));
            (a,b,c,d)=(d,new_b,b,c);
        }
        for (s,v) in state.iter_mut().zip([a,b,c,d]){*s=s.wrapping_add(v);}
    }
    let mut state=[0x67452301,0xefcdab89,0x98badcfe,0x10325476];
    let (chunks,last)=input.as_chunks::<64>();
    for b in chunks { block(&mut state,b); }
    let mut pad=[0u8;128];
    pad[..last.len()].copy_from_slice(last);
    pad[last.len()]=0x80;
    let end=if last.len()<56 {64}else{128};
    pad[end-8..end].copy_from_slice(&(input.len() as u64).wrapping_mul(8).to_le_bytes());
    for b in pad[..end].as_chunks::<64>().0{block(&mut state,b);}

    let [a,b,c,d]=state;
    // Explicit word byte reversal is host-independent: convert little-endian bytes to big-endian integers.
    [((u32::from_be_bytes(a.to_le_bytes()) as u64)<<32) | u64::from(u32::from_be_bytes(b.to_le_bytes())),
     ((u32::from_be_bytes(c.to_le_bytes()) as u64)<<32) | u64::from(u32::from_be_bytes(d.to_le_bytes()))]
}
#[derive(Debug, Clone)]
struct GradientLayer {
    offsets: [f64;3],
    permutation: [u8;256],
}
fn lerp_f32(t:f32,a:f32,b:f32)->f32 { a+t*(b-a) }
fn quintic_f32(t:f32)->f32 { t*t*t*(t*(t*6.0-15.0)+10.0) }
fn noise_wrap(x:f64)->f64 {
    const PERIOD:f64=33_554_432.0;
    let half=f64::from_bits((PERIOD/2.0).to_bits()-1);
    if x>=-half && x<half {x} else {x-(x/PERIOD+0.5).floor()*PERIOD}
}
impl GradientLayer {
    fn new(rng:&mut DimensionRandom)->Self {
        let offsets=std::array::from_fn(|_|rng.next_double()*256.0);
        let mut permutation=std::array::from_fn(|i|i as u8);
        for i in 0..256 {
            let j=i+rng.bounded_nonzero((256-i) as u32) as usize;
            permutation.swap(i,j);
        }
        Self{offsets,permutation}
    }
    fn perm(&self,i:i32)->i32 {i32::from(self.permutation[(i&255) as usize])}
    fn sample(&self, pos:[f64;3], smear:Option<f64>)->f32 {
        const G:[[f32;3];16]=[
            [1.,1.,0.],[-1.,1.,0.],[1.,-1.,0.],[-1.,-1.,0.],
            [1.,0.,1.],[-1.,0.,1.],[1.,0.,-1.],[-1.,0.,-1.],
            [0.,1.,1.],[0.,-1.,1.],[0.,1.,-1.],[0.,-1.,-1.],
            [1.,1.,0.],[0.,-1.,1.],[-1.,1.,0.],[0.,-1.,-1.],
        ];
        let shifted:[f64;3]=std::array::from_fn(|i|noise_wrap(pos[i])+self.offsets[i]);
        let base:[i32;3]=shifted.map(|v|v.floor() as i32);
        let f:[f64;3]=std::array::from_fn(|i|shifted[i]-f64::from(base[i]));
        let mut d=f.map(|v|v as f32);
        if let Some(s)=smear {
            let chosen=if pos[1]>=0.0 && pos[1]<f[1] {pos[1]} else {f[1]};
            let offset=(chosen/s+f64::from(1.0e-7_f32)).floor()*s;
            d[1]=(f[1]-offset) as f32;
        }
        let corner=|x:i32,y:i32,z:i32|{
            let g=G[(self.perm(self.perm(self.perm(base[0]+x)+base[1]+y)+base[2]+z)&15) as usize];
            g[0]*(d[0]-x as f32)+g[1]*(d[1]-y as f32)+g[2]*(d[2]-z as f32)
        };
        let [tx,ty,tz]=f.map(|v|quintic_f32(v as f32));
        let plane=|z|lerp_f32(ty,lerp_f32(tx,corner(0,0,z),corner(1,0,z)),lerp_f32(tx,corner(0,1,z),corner(1,1,z)));
        lerp_f32(tz,plane(0),plane(1))
    }
}
#[derive(Debug, Clone)]
struct NoiseLayer {
    gradient:GradientLayer,
    frequency:f64,
    amplitude:f32,
    smear:Option<f64>,
}
fn sample_noise_stack(layers:&[NoiseLayer],pos:[f64;3])->f32{
    let mut result=0.0f32;
    for l in layers{
        result+=l.amplitude*l.gradient.sample(pos.map(|v|v*l.frequency),l.smear);
    }
    result
}
/// Named vanilla 26.3 normal noise, built from the actual loaded noise registry.
/// The pinned 64 definitions all use the codec's ENABLED normalization.
#[derive(Debug, Clone)]
pub struct NamedWorldgenNoise { layers:Vec<NoiseLayer> }
impl NamedWorldgenNoise{
    pub fn from_assets(assets:&WorldgenAssets,random:&WorldgenRandomFactory,name:&str)->AssetResult<Self>{
        let p=assets.noises.get(name).ok_or_else(||invalid(format!("unknown noise {name}")))?;
        Self::from_parameters(random,name,p)
    }
    pub fn from_parameters(random:&WorldgenRandomFactory,name:&str,p:&NoiseParameters)->AssetResult<Self>{
        Self::from_dimension_parameters(DimensionRandomFactory::Xoroshiro(*random),name,p,None)
    }
    fn from_dimension_assets(assets:&WorldgenAssets,random:DimensionRandomFactory,name:&str,legacy_climate_seed:Option<i64>)->AssetResult<Self>{
        let p=assets.noises.get(name).ok_or_else(||invalid(format!("unknown noise {name}")))?;
        Self::from_dimension_parameters(random,name,p,legacy_climate_seed)
    }
    fn from_dimension_parameters(random:DimensionRandomFactory,name:&str,p:&NoiseParameters,legacy_climate_seed:Option<i64>)->AssetResult<Self>{
        let count=p.octave_count.unwrap_or(1);
        checked((1..=32).contains(&count)&&(-32..=32).contains(&p.base_octave)&&p.base_amplitude.is_finite()&&p.base_amplitude>=0.0,"invalid normal noise parameters")?;
        if let Some(m)=&p.amplitude_modifiers{
            checked(m.len()==count as usize && m.iter().all(|x|x.is_finite()),"invalid octave amplitude modifiers")?;
        }
        let mut freq=2.0f64.powi(p.base_octave);
        let mut amp=p.base_amplitude*(0.5f64.powi(1-count)/(0.5f64.powi(-count)-1.0));
        let mut octaves=Vec::new();
        let mut deviation_sq=0.0;
        let mut absolute_sum=0.0;
        let mut compensation=0.0;
        for i in 0..count {
            let m=p.amplitude_modifiers.as_ref().map_or(1.0,|v|v[i as usize]);
            if m!=0.0{
                let a=amp*m;
                let term=0.2702247831245211*a.abs();
                deviation_sq+=term*term;
                let compensated=a.abs()-compensation;
                let t=absolute_sum+compensated;
                compensation=(t-absolute_sum)-compensated;
                absolute_sum=t;
                octaves.push((p.base_octave+i,freq,a));
            }
            amp*=0.5;freq*=2.0;
        }
        let norm=if deviation_sq==0.0{0.0}else{((absolute_sum-compensation)*(1.0/3.0))/(deviation_sq.sqrt()*2.0f64.sqrt())};
        checked(norm.is_finite(),"nonfinite noise normalization")?;
        if let Some(seed)=legacy_climate_seed{
            // 26.3 LegacyFbmInitializer: zero octave is drawn even when
            // outside the actual array, then lower octaves descend through
            // the range. Missing slots consume exactly 262 nextInt calls.
            // NormalNoise adds the two whole stacks in sequence, with a
            // float layer amplitude multiplied by a float global factor.
            let zero=-p.base_octave;
            checked(zero>=count-1,"legacy nether positive octave unsupported by official initializer")?;
            let modifier=|i:i32|p.amplitude_modifiers.as_ref().map_or(1.0,|v|v[i as usize]);
            let mut rng=DimensionRandom::legacy(seed);
            let mut layers=Vec::with_capacity(octaves.len()*2);
            for scale in [1.0,1.0181268882175227]{
                let mut gradients=vec![None;count as usize];
                let first=GradientLayer::new(&mut rng);
                if zero<count&&modifier(zero)!=0.0{gradients[zero as usize]=Some(first);}
                for i in (0..zero).rev(){
                    if i<count&&modifier(i)!=0.0{gradients[i as usize]=Some(GradientLayer::new(&mut rng));}
                    else{rng.consume_legacy_ints(262)?;}
                }
                let mut f=2.0f64.powi(p.base_octave);
                let mut a=2.0f64.powi(count-1)/(2.0f64.powi(count)-1.0);
                let factor=(norm*p.base_amplitude) as f32;
                for (i,g) in gradients.into_iter().enumerate(){
                    if let Some(gradient)=g{layers.push(NoiseLayer{gradient,frequency:f*scale,amplitude:(a*modifier(i as i32)) as f32*factor,smear:None});}
                    f*=2.0;a/=2.0;
                }
            }
            return Ok(Self{layers});
        }
        let mut rng=random.random_for_hash(name);
        let first=rng.fork_positional();let second=rng.fork_positional();
        let mut layers=Vec::with_capacity(octaves.len()*2);
        for (index,frequency,a) in octaves{
            let key=format!("octave_{index}");
            let amplitude=(a*norm) as f32;
            checked(amplitude.is_finite(),"nonfinite octave amplitude")?;
            for (factory,scale) in [(first,1.0),(second,1.0181268882175227)]{
                layers.push(NoiseLayer{gradient:GradientLayer::new(&mut factory.random_for_hash(&key)),frequency:frequency*scale,amplitude,smear:None});
            }
        }
        Ok(Self{layers})
    }
    pub fn sample(&self,x:f64,y:f64,z:f64)->f32{
        sample_noise_stack(&self.layers,[x,y,z])
    }
}
/// Official 26.3 old_blended_noise terrain sampler, including smeared
/// vertical gradient layers and the three independently drawn FBM stacks.
#[derive(Debug, Clone)]
pub struct BlendedTerrainNoise{
    min:Vec<NoiseLayer>,max:Vec<NoiseLayer>,main:Vec<NoiseLayer>,
    xz:f64,y:f64,xz_factor:f64,y_factor:f64,
}
impl BlendedTerrainNoise{
    pub fn from_world_seed(random:&WorldgenRandomFactory,xz_scale:f64,y_scale:f64,xz_factor:f64,y_factor:f64,smear_scale_multiplier:f64)->AssetResult<Self>{
        Self::from_random(DimensionRandom::Xoroshiro(random.from_hash("minecraft:terrain")),xz_scale,y_scale,xz_factor,y_factor,smear_scale_multiplier)
    }
    fn from_random(mut rng:DimensionRandom,xz_scale:f64,y_scale:f64,xz_factor:f64,y_factor:f64,smear_scale_multiplier:f64)->AssetResult<Self>{
        checked([xz_scale,y_scale,xz_factor,y_factor].iter().all(|v|(0.001..=1000.0).contains(v))&&(1.0..=8.0).contains(&smear_scale_multiplier),"invalid blended noise scale")?;
        fn fbm(rng:&mut DimensionRandom,count:i32,smear:f64,total:f64)->Vec<NoiseLayer>{
            let mut frequency=1.0;
            let mut amplitude=total/(2.0f64.powi(count)-1.0);
            let mut layers=Vec::with_capacity(count as usize);
            for _ in 0..count{
                layers.push(NoiseLayer{gradient:GradientLayer::new(rng),frequency,amplitude:amplitude as f32,smear:Some(smear*frequency)});
                frequency*=0.5;amplitude*=2.0;
            }
            layers
        }
        let xz=684.412*xz_scale;
        let y=684.412*y_scale;
        let smear=y*smear_scale_multiplier;
        let min=fbm(&mut rng,16,smear,0.9999847412109375);
        let max=fbm(&mut rng,16,smear,0.9999847412109375);
        let main=fbm(&mut rng,8,smear/y_factor,12.75);
        Ok(Self{min,max,main,xz,y,xz_factor,y_factor})
    }
    pub fn sample(&self,x:i32,y:i32,z:i32)->f32{
        let pos=[f64::from(x)*self.xz,f64::from(y)*self.y,f64::from(z)*self.xz];
        let main=[f64::from(x)*(self.xz/self.xz_factor),f64::from(y)*(self.y/self.y_factor),f64::from(z)*(self.xz/self.xz_factor)];
        let alpha=(sample_noise_stack(&self.main,main)+0.5).clamp(0.0,1.0);
        if alpha==0.0{return sample_noise_stack(&self.min,pos);}
        if alpha==1.0{return sample_noise_stack(&self.max,pos);}
        lerp_f32(alpha,sample_noise_stack(&self.min,pos),sample_noise_stack(&self.max,pos))
    }
}


/// Six sampled climate coordinates plus the seventh fixed-zero comparison
/// coordinate for the ParameterPoint offset. The reference quantizer
/// multiplies in f32 before truncating toward zero.
pub fn quantize_climate_coordinate(value:f32)->i64{
    (value*10_000.0) as i64
}
type ClimateBounds=[(i64,i64);7];
#[derive(Debug)]
struct ClimateLeaf{
    bounds:ClimateBounds,
    biome:String,
}
#[derive(Debug)]
struct ClimateNode{
    bounds:ClimateBounds,
    branch:ClimateBranch,
}
#[derive(Debug)]
enum ClimateBranch{Leaf(usize),Children(Vec<ClimateNode>)}
fn climate_bounds<'a>(mut spaces:impl Iterator<Item=&'a ClimateBounds>)->AssetResult<ClimateBounds>{
    let mut out=*spaces.next().ok_or_else(||invalid("empty climate tree branch"))?;
    for bounds in spaces{
        for (target,input) in out.iter_mut().zip(bounds){
            target.0=target.0.min(input.0);target.1=target.1.max(input.1);
        }
    }
    Ok(out)
}
fn climate_sort_key(bounds:&ClimateBounds,axis:usize,absolute:bool)->[i64;7]{
    std::array::from_fn(|i|{
        let (lo,hi)=bounds[(axis+i)%7];
        let center=(lo+hi)/2;
        if absolute{center.abs()}else{center}
    })
}
fn climate_cost(bounds:&ClimateBounds)->i64{
    bounds.iter().map(|(lo,hi)|hi-lo).sum()
}
fn climate_distance(bounds:&ClimateBounds,target:&[i64;7])->AssetResult<i64>{
    // The actual climate register uses long squared distance. Reject overflow
    // rather than returning a biome unrelated to a malformed query.
    let mut total=0i64;
    for ((lo,hi),&p) in bounds.iter().zip(target){
        let upper=p.checked_sub(*hi).ok_or_else(||invalid("climate distance overflow"))?;
        let lower=lo.checked_sub(p).ok_or_else(||invalid("climate distance overflow"))?;
        let d=upper.max(lower).max(0);
        total=total.checked_add(d.checked_mul(d).ok_or_else(||invalid("climate squared distance overflow"))?).ok_or_else(||invalid("climate summed distance overflow"))?;
    }
    Ok(total)
}
impl ClimateNode{
    fn build(leaves:&[ClimateLeaf],mut ids:Vec<usize>)->AssetResult<Self>{
        const FANOUT:usize=19;
        let bounds=climate_bounds(ids.iter().map(|&i|&leaves[i].bounds))?;
        if ids.len()==1{
            return Ok(Self{bounds,branch:ClimateBranch::Leaf(ids[0])});
        }
        if ids.len()<=FANOUT{
            ids.sort_by_key(|&i|leaves[i].bounds.iter().map(|(lo,hi)|((lo+hi)/2).abs()).sum::<i64>());
            return Ok(Self{bounds,branch:ClimateBranch::Children(ids.into_iter().map(|i|Self{bounds:leaves[i].bounds,branch:ClimateBranch::Leaf(i)}).collect())});
        }
        // The reference bucket size is the largest fanout power strictly
        // below N (its log formula uses N - 0.01). Integer computation
        // avoids rounding at exact powers of 19.
        let mut size=1usize;
        while size <= (ids.len()-1)/FANOUT {size*=FANOUT;}
        let mut best_cost=i64::MAX;
        let mut best_axis=0usize;
        let mut best=Vec::<(ClimateBounds,Vec<usize>)>::new();
        for axis in 0..7{
            // Stable, cyclic comparisons are needed for equal-range rows.
            ids.sort_by_key(|&i|climate_sort_key(&leaves[i].bounds,axis,false));
            let mut buckets=Vec::new();
            let mut cost=0i64;
            for chunk in ids.chunks(size){
                let space=climate_bounds(chunk.iter().map(|&i|&leaves[i].bounds))?;
                cost+=climate_cost(&space);
                buckets.push((space,chunk.to_vec()));
            }
            if cost<best_cost{best_cost=cost;best_axis=axis;best=buckets;}
        }
        best.sort_by_key(|(space,_)|climate_sort_key(space,best_axis,true));
        let children=best.into_iter().map(|(_,ids)|Self::build(leaves,ids)).collect::<AssetResult<Vec<_>>>()?;
        Ok(Self{bounds,branch:ClimateBranch::Children(children)})
    }
    fn nearest(&self,target:&[i64;7],best:&mut Option<(usize,i64)>)->AssetResult<()>{
        let bound=climate_distance(&self.bounds,target)?;
        if best.is_some_and(|(_,d)|bound>=d){return Ok(());}
        match &self.branch{
            ClimateBranch::Leaf(i)=>{*best=Some((*i,bound));}
            ClimateBranch::Children(children)=>{
                for child in children{child.nearest(target,best)?;}
            }
        }
        Ok(())
    }
}
/// The 26.3 MultiNoise climate index over the actual 7,594 pinned rows.
/// Six climate coordinates are input; an offset interval participates in the
/// squared-distance comparison as the seventh axis.
#[derive(Debug)]
pub struct BiomeClimateTree{leaves:Vec<ClimateLeaf>,root:ClimateNode}
impl BiomeClimateTree{
    pub fn from_assets(assets:&WorldgenAssets)->AssetResult<Self>{
        checked(assets.biome_parameters.len()==7594,"official Overworld climate entry count mismatch")?;
        let mut leaves=Vec::with_capacity(assets.biome_parameters.len());
        for p in &assets.biome_parameters{
            checked(assets.biomes.contains_key(&p.biome),"climate row references unknown biome")?;
            let ranges=[p.temperature,p.humidity,p.continentalness,p.erosion,p.depth,p.weirdness,ClimateRange{min:p.offset,max:p.offset}];
            let mut bounds=[(0,0);7];
            for (bound,r) in bounds.iter_mut().zip(ranges){
                checked(r.min.is_finite()&&r.max.is_finite()&&r.min<=r.max,"invalid climate interval")?;
                let a=quantize_climate_coordinate(r.min as f32);
                let b=quantize_climate_coordinate(r.max as f32);
                // Loaded official intervals are in [-1.2,1.1]; reject
                // hostile modified in-memory params before arithmetic.
                checked(a>=-20_000&&b<=20_000,"climate parameter outside supported physical registry range")?;
                *bound=(a,b);
            }
            leaves.push(ClimateLeaf{bounds,biome:p.biome.clone()});
        }
        let root=ClimateNode::build(&leaves,(0..leaves.len()).collect())?;
        Ok(Self{leaves,root})
    }
    pub fn entry_count(&self)->usize{self.leaves.len()}
    /// Use one explicit cursor per sampling traversal. Vanilla retains the
    /// last result per thread; equal distances preserve that prior leaf.
    /// A cursor avoids sharing order-dependent tie state between threads.
    pub fn cursor(&self)->BiomeClimateCursor<'_>{
        BiomeClimateCursor{tree:self,last:None}
    }
}
pub struct BiomeClimateCursor<'a>{tree:&'a BiomeClimateTree,last:Option<usize>}
impl<'a> BiomeClimateCursor<'a>{
    /// Order: temperature, humidity (vegetation), continentalness, erosion,
    /// depth, weirdness (ridges); all are actual world density outputs.
    pub fn find(&mut self,coordinates:[f32;6])->AssetResult<&'a str>{
        checked(coordinates.iter().all(|v|v.is_finite()),"nonfinite climate query")?;
        let mut target=[0i64;7];
        for (out,v) in target.iter_mut().zip(coordinates){*out=quantize_climate_coordinate(v);}
        let mut best=self.last.map(|i|climate_distance(&self.tree.leaves[i].bounds,&target).map(|d|(i,d))).transpose()?;
        self.tree.root.nearest(&target,&mut best)?;
        let (idx,_)=best.ok_or_else(||invalid("empty climate search"))?;
        self.last=Some(idx);
        Ok(&self.tree.leaves[idx].biome)
    }
}

type DensityNodeId=usize;
#[derive(Debug,Clone,Copy)]
enum DensityUnary{Abs,Cube,HalfNegative,Log,Negate,QuarterNegative,Reciprocal,Sign,Sqrt,Square,Squeeze}
#[derive(Debug,Clone,Copy)]
enum DensityBinary{Add,Sub,Mul,Div,Min,Max,Pow}
#[derive(Debug,Clone,Copy)]
enum DensityRound{Ceil,Floor,Round,Truncate}
#[derive(Debug,Clone,Copy)]
enum DensityShift{All,A,B}
#[derive(Debug,Clone,Copy)]
enum DensityTiling{Clamp,Repeat,MirroredRepeat}
#[derive(Debug,Clone,Copy)]
enum DensityDistance{Euclidean,Squared,Manhattan,Chebyshev}
#[derive(Debug,Clone)]
struct DensityKnot{location:f32,derivative:f32,value:DensityNodeId}
#[derive(Debug)]
enum CompiledDensityOp{
    Constant(f32),Beardifier,Unary(DensityUnary,DensityNodeId),Binary(DensityBinary,DensityNodeId,DensityNodeId),
    Round(DensityRound,DensityNodeId,DensityNodeId),
    Cache(DensityNodeId),Interpolate{input:DensityNodeId,cell:[i32;3]},
    Clamp{input:DensityNodeId,min:f32,max:f32},
    Range{input:DensityNodeId,min:f32,max:f32,inside:DensityNodeId,outside:DensityNodeId},
    Intervals{input:DensityNodeId,thresholds:Vec<f32>,choices:Vec<DensityNodeId>},
    Lerp{alpha:DensityNodeId,first:DensityNodeId,second:DensityNodeId},
    Spline{coordinate:DensityNodeId,knots:Vec<DensityKnot>},
    Gradient{axis:usize,from:i32,to:i32,start:f32,slope:f32,tiling:DensityTiling},
    Slice{input:DensityNodeId,axis:usize,coordinate:i32},
    FindTop{density:DensityNodeId,upper:DensityNodeId,lower:i32,cell:i32},
    Noise{noise:usize,xz:f64,y:f64,shift:[Option<DensityNodeId>;3]},
    Shift{noise:usize,mode:DensityShift},Blended(usize),EndIslands,
    Distance{point:[i32;3],metric:DensityDistance},
}
#[derive(Debug)]
struct CompiledDensityNode{axes:u8,op:CompiledDensityOp}
#[derive(Debug)]
struct EndIslandNoise{permutation:[u8;256]}
impl EndIslandNoise{
    fn legacy_state(seed:i64)->u64{(seed as u64^0x5deece66d)&((1u64<<48)-1)}
    fn legacy_next(s:&mut u64,bits:u32)->u32{
        *s=s.wrapping_mul(0x5deece66d).wrapping_add(11)&((1u64<<48)-1);
        (*s>>(48-bits)) as u32
    }
    fn new(seed:i64)->Self{
        let mut state=Self::legacy_state(seed);
        for _ in 0..17292{Self::legacy_next(&mut state,32);}
        Self::from_legacy_state(&mut state)
    }
    fn from_legacy_state(state:&mut u64)->Self{
        fn next(s:&mut u64,bits:u32)->u32{EndIslandNoise::legacy_next(s,bits)}
        fn bound(s:&mut u64,n:u32)->u32{
            if n.is_power_of_two(){return ((u64::from(n)*u64::from(next(s,31)))>>31) as u32;}
            loop{let a=next(s,31);let b=a%n;if (a.wrapping_sub(b).wrapping_add(n-1) as i32)>=0{return b;}}
        }
        // SimplexNoise(..., true) still consumes three nextDouble calls,
        // although their offsets are multiplied by zero.
        for _ in 0..3{next(state,26);next(state,27);}
        let mut permutation=std::array::from_fn(|i|i as u8);
        for i in 0..256{let j=i+bound(state,(256-i) as u32) as usize;permutation.swap(i,j);}
        Self{permutation}
    }
    fn simplex(&self,x:f64,y:f64)->f32{
        let f=(3.0f64.sqrt()-1.0)*0.5;
        let g=(3.0-3.0f64.sqrt())/6.0;
        let skew=(x+y)*f;
        let i=(x+skew).floor() as i32;
        let j=(y+skew).floor() as i32;
        let unskew=f64::from(i.wrapping_add(j))*g;
        let a=x-(f64::from(i)-unskew);let b=y-(f64::from(j)-unskew);
        let (di,dj)=if a>b{(1,0)}else{(0,1)};
        let perm=|n:i32|i32::from(self.permutation[(n&255) as usize]);
        let corner=|dx:i32,dy:i32,px:f64,py:f64|{
            const G:[[f64;2];12]=[[1.,1.],[-1.,1.],[1.,-1.],[-1.,-1.],[1.,0.],[-1.,0.],[1.,0.],[-1.,0.],[0.,1.],[0.,-1.],[0.,1.],[0.,-1.]];
            let grad=G[(perm(i+dx+perm(j+dy))%12) as usize];
            let t=0.5-px*px-py*py;
            if t<0.0{0.0}else{let q=t*t;q*q*(grad[0]*px+grad[1]*py)}
        };
        (70.0*(corner(0,0,a,b)+corner(di,dj,a-f64::from(di)+g,b-f64::from(dj)+g)+corner(1,1,a-1.0+2.0*g,b-1.0+2.0*g))) as f32
    }
    fn sample(&self,x:i32,z:i32)->f32{
        let x=x/8;let z=z/8;
        let (cx,cz)=(x/2,z/2);let (rx,rz)=(x%2,z%2);
        let mut height=-100.0f32;
        for dx in -12..=12{for dz in -12..=12{
            let ax=i64::from(cx+dx);let az=i64::from(cz+dz);
            if ax*ax+az*az>4096&&self.simplex(ax as f64,az as f64)< -0.9{
                let scale=((ax as f32).abs()*3439.0+(az as f32).abs()*147.0)%13.0+9.0;
                let px=(rx-dx*2) as f32;let pz=(rz-dz*2) as f32;
                height=height.max((100.0-(px*px+pz*pz).sqrt()*scale).clamp(-100.0,80.0));
            }
        }}
        (height-8.0)/128.0
    }
}
/// Compiled fresh-terrain density graph. Legacy blending remains empty-region
/// alpha=1/offset=0; the beardifier node samples a concrete optional per-chunk
/// structure-density context. A cursor without starts retains the P0 behavior.
#[derive(Debug)]
pub struct CompiledDensityGraph{
    nodes:Vec<CompiledDensityNode>,
    names:BTreeMap<String,DensityNodeId>,
    router:BTreeMap<String,DensityNodeId>,
    aquifers:BTreeMap<String,DensityNodeId>,
    noises:Vec<NamedWorldgenNoise>,
    blended:Vec<BlendedTerrainNoise>,
    end:EndIslandNoise,
}
struct DensityCompiler<'a>{
    assets:&'a WorldgenAssets,random:DimensionRandomFactory,seed:i64,legacy:bool,
    graph:CompiledDensityGraph,visiting:BTreeSet<String>,noise_names:BTreeMap<String,usize>,
}
fn density_float(value:f64)->AssetResult<f32>{
    let f=value as f32;checked(f.is_finite(),"density parameter exceeds finite f32")?;Ok(f)
}
impl<'a> DensityCompiler<'a>{
    fn add(&mut self,op:CompiledDensityOp,axes:u8)->DensityNodeId{
        let id=self.graph.nodes.len();self.graph.nodes.push(CompiledDensityNode{axes,op});id
    }
    fn axes(&self,id:DensityNodeId)->u8{self.graph.nodes[id].axes}
    fn constant(&mut self,value:f32)->DensityNodeId{self.add(CompiledDensityOp::Constant(value),0)}
    fn noise(&mut self,name:&str)->AssetResult<usize>{
        if let Some(&id)=self.noise_names.get(name){return Ok(id);}
        // RandomState.CompileContext uses the two dedicated legacy Nether
        // climate FBMs regardless of the ordinary named noise factory.
        let special=match name{"minecraft:nether/temperature"=>Some(self.seed),"minecraft:nether/vegetation"=>Some(self.seed.wrapping_add(1)),_=>None};
        let noise=NamedWorldgenNoise::from_dimension_assets(self.assets,self.random,name,special)?;
        let id=self.graph.noises.len();self.graph.noises.push(noise);self.noise_names.insert(name.to_owned(),id);Ok(id)
    }
    fn named(&mut self,name:&str)->AssetResult<DensityNodeId>{
        if let Some(&id)=self.graph.names.get(name){return Ok(id);}
        checked(self.visiting.insert(name.to_owned()),"cyclic density reference")?;
        let expr=self.assets.densities.get(name).ok_or_else(||invalid(format!("missing density {name}")))?;
        let id=self.compile(expr)?;
        self.visiting.remove(name);self.graph.names.insert(name.to_owned(),id);Ok(id)
    }
    fn spline(&mut self,s:&DensitySpline)->AssetResult<DensityNodeId>{
        let coordinate=self.compile(&s.coordinate)?;
        let mut axes=self.axes(coordinate);
        let mut knots=Vec::with_capacity(s.points.len());
        for p in &s.points{
            let location=density_float(p.location)?;let derivative=density_float(p.derivative)?;
            checked(knots.last().is_none_or(|k:&DensityKnot|k.location<location),"spline locations collide in f32")?;
            let value=match &p.value{SplineValue::Constant(v)=>self.constant(density_float(*v)?),SplineValue::Spline(v)=>self.spline(v)?};
            axes|=self.axes(value);knots.push(DensityKnot{location,derivative,value});
        }
        checked(!knots.is_empty(),"empty spline")?;
        Ok(self.add(CompiledDensityOp::Spline{coordinate,knots},axes))
    }
    fn compile(&mut self,expr:&DensityExpr)->AssetResult<DensityNodeId>{
        let (kind,args)=match expr{
            DensityExpr::Constant(v)=>return Ok(self.constant(density_float(*v)?)),
            DensityExpr::Reference(name)=>return self.named(name),
            DensityExpr::Node{kind,args}=>(kind.as_str(),args),
        };
        let k=kind.strip_prefix("minecraft:").ok_or_else(||invalid("density namespace"))?;
        let number=|n:&str|->AssetResult<f64>{if let Some(DensityValue::Number(v))=args.get(n){Ok(*v)}else{Err(invalid(format!("missing number {n} in {kind}")))}};
        let integer=|n:&str|->AssetResult<i32>{if let Some(DensityValue::Integer(v))=args.get(n){Ok(*v)}else{Err(invalid(format!("missing integer {n} in {kind}")))}};
        let expression=|n:&str|->AssetResult<&DensityExpr>{if let Some(DensityValue::Expression(v))=args.get(n){Ok(v)}else{Err(invalid(format!("missing expression {n} in {kind}")))}};
        let resource=|n:&str|->AssetResult<&str>{if let Some(DensityValue::Resource(v))=args.get(n){Ok(v)}else{Err(invalid(format!("missing resource {n} in {kind}")))}};
        let axis=||->AssetResult<usize>{if let Some(DensityValue::Axis(a))=args.get("axis"){match a.as_str(){"x"=>Ok(0),"y"=>Ok(1),"z"=>Ok(2),other=>Err(invalid(format!("unknown axis {other}")))}}else{Err(invalid("missing axis"))}};
        let f=|n:&str|density_float(number(n)?);
        let mut axes=0u8;
        let op=match k{
            "constant"=>CompiledDensityOp::Constant(f("value")?),
            "beardifier"=>{axes=7;CompiledDensityOp::Beardifier},
            "blend_offset"=>CompiledDensityOp::Constant(0.0),
            "blend_alpha"=>CompiledDensityOp::Constant(1.0),
            "blend_density"=>return self.compile(expression("input")?),
            "end_outer_islands"=>{axes=5;CompiledDensityOp::EndIslands},
            "abs"|"cube"|"half_negative"|"log"|"negate"|"quarter_negative"|"reciprocal"|"sign"|"sqrt"|"square"|"squeeze"=>{
                let op=match k{
                    "abs"=>DensityUnary::Abs,"cube"=>DensityUnary::Cube,"half_negative"=>DensityUnary::HalfNegative,"log"=>DensityUnary::Log,
                    "negate"=>DensityUnary::Negate,"quarter_negative"=>DensityUnary::QuarterNegative,"reciprocal"=>DensityUnary::Reciprocal,
                    "sign"=>DensityUnary::Sign,"sqrt"=>DensityUnary::Sqrt,"square"=>DensityUnary::Square,"squeeze"=>DensityUnary::Squeeze,
                    other=>return Err(invalid(format!("unknown unary {other}"))),
                };
                let input=self.compile(expression("input")?)?;axes=self.axes(input);CompiledDensityOp::Unary(op,input)
            }
            "add"|"sub"|"mul"|"div"|"min"|"max"|"pow"=>{
                let (op,left,right)=match k{
                    "add"=>(DensityBinary::Add,"left","right"),"sub"=>(DensityBinary::Sub,"left","right"),
                    "mul"=>(DensityBinary::Mul,"left","right"),"div"=>(DensityBinary::Div,"left","right"),
                    "min"=>(DensityBinary::Min,"left","right"),"max"=>(DensityBinary::Max,"left","right"),
                    "pow"=>(DensityBinary::Pow,"base","exponent"),other=>return Err(invalid(format!("unknown binary {other}"))),
                };
                let a=self.compile(expression(left)?)?;let b=self.compile(expression(right)?)?;axes=self.axes(a)|self.axes(b);
                CompiledDensityOp::Binary(op,a,b)
            }
            "ceil"|"floor"|"round"|"truncate"=>{
                let mode=match k{"ceil"=>DensityRound::Ceil,"floor"=>DensityRound::Floor,"round"=>DensityRound::Round,"truncate"=>DensityRound::Truncate,other=>return Err(invalid(format!("unknown round mode {other}")))};
                let input=self.compile(expression("input")?)?;
                let multiple=if args.contains_key("multiple"){self.compile(expression("multiple")?)?}else{self.constant(1.0)};
                axes=self.axes(input)|self.axes(multiple);CompiledDensityOp::Round(mode,input,multiple)
            }
            "cache"=>{let input=self.compile(expression("input")?)?;axes=self.axes(input);CompiledDensityOp::Cache(input)}
            "clamp"=>{let input=self.compile(expression("input")?)?;axes=self.axes(input);let min=f("min")?;let max=f("max")?;checked(min<=max,"inverted density clamp")?;CompiledDensityOp::Clamp{input,min,max}}
            "range_choice"=>{let input=self.compile(expression("input")?)?;let inside=self.compile(expression("when_in_range")?)?;let outside=self.compile(expression("when_out_of_range")?)?;axes=self.axes(input)|self.axes(inside)|self.axes(outside);CompiledDensityOp::Range{input,min:f("min_inclusive")?,max:f("max_exclusive")?,inside,outside}}
            "interval_select"=>{
                let input=self.compile(expression("input")?)?;axes=self.axes(input);
                let Some(DensityValue::Numbers(raw))=args.get("thresholds")else{return Err(invalid("missing density thresholds"));};
                let thresholds=raw.iter().map(|v|density_float(*v)).collect::<AssetResult<Vec<_>>>()?;
                let Some(DensityValue::Expressions(raw_choices))=args.get("functions")else{return Err(invalid("missing density choices"));};
                let choices=raw_choices.iter().map(|s|self.compile(s)).collect::<AssetResult<Vec<_>>>()?;
                checked(thresholds.windows(2).all(|w|w[0]<w[1])&&choices.len()==thresholds.len()+1,"invalid density intervals")?;
                for &choice in &choices{axes|=self.axes(choice);}
                CompiledDensityOp::Intervals{input,thresholds,choices}
            }
            "lerp"=>{let alpha=self.compile(expression("alpha")?)?;let first=self.compile(expression("first")?)?;let second=self.compile(expression("second")?)?;axes=self.axes(alpha)|self.axes(first)|self.axes(second);CompiledDensityOp::Lerp{alpha,first,second}}
            "spline"=>{let Some(DensityValue::Spline(s))=args.get("spline")else{return Err(invalid("missing density spline"));};return self.spline(s);}
            "gradient"=>{
                let axis=axis()?;axes=1<<axis;let from=integer("from_coordinate")?;let to=integer("to_coordinate")?;
                let span=to.checked_sub(from).ok_or_else(||invalid("gradient coordinate overflow"))?;
                checked(span!=0,"zero gradient span")?;
                let tiling=match args.get("tiling"){
                    None=>DensityTiling::Clamp,Some(DensityValue::Tiling(v))=>match v.as_str(){"clamp_to_edge"=>DensityTiling::Clamp,"repeat"=>DensityTiling::Repeat,"mirrored_repeat"=>DensityTiling::MirroredRepeat,other=>return Err(invalid(format!("unknown tiling {other}")))},
                    Some(other)=>return Err(invalid(format!("invalid tiling {other:?}"))),
                };
                let start=f("from_value")?;let slope=(f("to_value")?-start)/(span as f32);
                CompiledDensityOp::Gradient{axis,from,to,start,slope,tiling}
            }
            "slice"=>{let input=self.compile(expression("input")?)?;let axis=axis()?;axes=self.axes(input)&!(1<<axis);CompiledDensityOp::Slice{input,axis,coordinate:integer("coordinate")?}}
            "interpolated"=>{let input=self.compile(expression("input")?)?;axes=self.axes(input);let xz=integer("cell_size_xz")?;let y=integer("cell_size_y")?;checked(xz>0&&y>0,"nonpositive interpolation cell")?;CompiledDensityOp::Interpolate{input,cell:[xz,y,xz]}}
            "find_top_surface"=>{
                let density=self.compile(expression("density")?)?;let upper=self.compile(expression("upper_bound")?)?;axes=(self.axes(density)&5)|self.axes(upper);
                let lower=integer("lower_bound")?;let cell=integer("cell_height")?;checked(cell>0,"nonpositive top surface step")?;
                CompiledDensityOp::FindTop{density,upper,lower,cell}
            }
            "noise"=>{
                let noise=self.noise(resource("noise")?)?;let xz=number("xz_scale")?;let y=number("y_scale")?;
                if xz!=0.0{axes|=5;}
                if y!=0.0{axes|=2;}
                let mut shift=[None;3];for (i,key) in ["shift_x","shift_y","shift_z"].iter().enumerate(){if args.contains_key(*key){let n=self.compile(expression(key)?)?;axes|=self.axes(n);shift[i]=Some(n);}}
                CompiledDensityOp::Noise{noise,xz,y,shift}
            }
            "shift"|"shift_a"|"shift_b"=>{
                let noise=self.noise(resource("noise")?)?;
                let mode=match k{"shift"=>{axes=7;DensityShift::All},"shift_a"=>{axes=5;DensityShift::A},"shift_b"=>{axes=5;DensityShift::B},other=>return Err(invalid(format!("unknown shift {other}")))};
                CompiledDensityOp::Shift{noise,mode}
            }
            "old_blended_noise"=>{
                axes=7;
                let rng=if self.legacy{DimensionRandom::legacy(self.seed)}else{self.random.random_for_hash("minecraft:terrain")};
                let n=BlendedTerrainNoise::from_random(rng,number("xz_scale")?,number("y_scale")?,number("xz_factor")?,number("y_factor")?,number("smear_scale_multiplier")?)?;
                let id=self.graph.blended.len();self.graph.blended.push(n);CompiledDensityOp::Blended(id)
            }
            "distance_to_point"=>{
                axes=7;let Some(DensityValue::Numbers(v))=args.get("point")else{return Err(invalid("missing distance point"));};
                checked(v.len()==3&&v.iter().all(|n|n.fract()==0.0&&*n>=f64::from(i32::MIN)&&*n<=f64::from(i32::MAX)),"distance point must be i32 vector")?;
                let point=[v[0] as i32,v[1] as i32,v[2] as i32];
                let Some(DensityValue::Metric(m))=args.get("metric")else{return Err(invalid("missing distance metric"));};
                let metric=match m.as_str(){"euclidean"=>DensityDistance::Euclidean,"euclidean_squared"=>DensityDistance::Squared,"manhattan"=>DensityDistance::Manhattan,"chebyshev"=>DensityDistance::Chebyshev,other=>return Err(invalid(format!("unknown distance metric {other}")))};
                CompiledDensityOp::Distance{point,metric}
            }
            other=>return Err(invalid(format!("unknown density operator {other}"))),
        };
        Ok(self.add(op,axes))
    }
}

impl CompiledDensityGraph{
    pub fn compile_overworld(assets:&WorldgenAssets,seed:i64)->AssetResult<Self>{
        let settings=assets.noise_settings.get("minecraft:overworld").ok_or_else(||invalid("missing overworld settings"))?;
        checked(!settings.legacy_random_source,"overworld unexpected legacy random mode")?;
        checked(settings.aquifers.is_some(),"overworld aquifer configuration absent")?;
        Self::compile_dimension(assets,"minecraft:overworld",seed)
    }
    /// Compile the dimension's actual noise settings with their selected
    /// legacy/Xoroshiro RandomState. A missing aquifer map is valid for
    /// Nether and End and is never filled with Overworld defaults.
    pub fn compile_dimension(assets:&WorldgenAssets,noise_settings_id:&str,seed:i64)->AssetResult<Self>{
        let settings=assets.noise_settings.get(noise_settings_id).ok_or_else(||invalid(format!("missing noise settings {noise_settings_id}")))?;
        let legacy=settings.legacy_random_source;
        let mut c=DensityCompiler{
            assets,random:DimensionRandomFactory::from_world_seed(seed,legacy),seed,legacy,
            graph:Self{nodes:Vec::new(),names:BTreeMap::new(),router:BTreeMap::new(),aquifers:BTreeMap::new(),noises:Vec::new(),blended:Vec::new(),end:EndIslandNoise::new(seed)},
            visiting:BTreeSet::new(),noise_names:BTreeMap::new(),
        };
        for name in assets.densities.keys(){c.named(name)?;}
        for (name,expr) in &settings.router{let id=c.compile(expr)?;c.graph.router.insert(name.clone(),id);}
        if let Some(aquifers)=&settings.aquifers{
            for (name,expr) in aquifers{let id=c.compile(expr)?;c.graph.aquifers.insert(name.clone(),id);}
            checked(c.graph.aquifers.keys().map(String::as_str).collect::<BTreeSet<_>>()==BTreeSet::from(["barrier","exclusion","fluid_level_floodedness","fluid_level_spread","lava","surface_level"]),"official aquifer graph mismatch")?;
        }
        checked(c.graph.router.keys().map(String::as_str).collect::<BTreeSet<_>>()==BTreeSet::from(["chunk_surface_level","continents","depth","erosion","final_density","ridges","temperature","vegetation"]),"official dimension router mismatch")?;
        Ok(c.graph)
    }
    pub fn has_aquifers(&self)->bool{!self.aquifers.is_empty()}
    pub fn node_count(&self)->usize{self.nodes.len()}
    pub fn cursor(&self)->DensityCursor<'_>{self.cursor_with_beardifier(None)}
    pub fn cursor_with_beardifier<'b>(&'b self,beardifier:Option<&'b crate::worldgen_p1::BeardifierDensity>)->DensityCursor<'b>{
        DensityCursor{graph:self,beardifier,cache:BTreeMap::new(),corners:BTreeMap::new()}
    }
}
/// Chunk-local evaluator state, not shared between concurrent generation.
/// The explicit cache nodes are reused across points in the same traversal,
/// with irrelevant dimensions collapsed. Interpolation reuses its exact
/// corner lattice; it never replaces the official inner density graph.
pub struct DensityCursor<'a>{
    graph:&'a CompiledDensityGraph,
    beardifier:Option<&'a crate::worldgen_p1::BeardifierDensity>,
    cache:BTreeMap<(DensityNodeId,[i32;3]),f32>,
    corners:BTreeMap<(DensityNodeId,[i32;3]),f32>,
}
fn density_min(a:f32,b:f32)->f32{
    if a.is_nan(){a}else if b.is_nan(){b}else if a==b&&a==0.0{f32::from_bits(a.to_bits()|b.to_bits())}else{a.min(b)}
}
fn density_max(a:f32,b:f32)->f32{
    if a.is_nan(){a}else if b.is_nan(){b}else if a==b&&a==0.0{f32::from_bits(a.to_bits()&b.to_bits())}else{a.max(b)}
}
fn density_clamp(x:f32,lo:f32,hi:f32)->f32{
    if x<lo{lo}else{density_min(x,hi)}
}
fn density_round(v:f32,mode:DensityRound)->f32{
    match mode{
        DensityRound::Ceil=>v.ceil(),DensityRound::Floor=>v.floor(),
        DensityRound::Round=>((f64::from(v)+0.5).floor() as i32) as f32,
        DensityRound::Truncate=>v.trunc(),
    }
}
fn density_floor_mod(a:i32,b:i32)->i32{
    let r=a.wrapping_rem(b);
    if r!=0&&(r<0)!=(b<0){r.wrapping_add(b)}else{r}
}
impl DensityCursor<'_>{
    pub fn clear_traversal(&mut self){self.cache.clear();self.corners.clear();}
    pub fn named(&mut self,name:&str,x:i32,y:i32,z:i32)->AssetResult<f32>{
        let id=*self.graph.names.get(name).ok_or_else(||invalid(format!("unknown compiled density {name}")))?;
        Ok(self.eval(id,[x,y,z]))
    }
    pub fn router(&mut self,name:&str,x:i32,y:i32,z:i32)->AssetResult<f32>{
        let id=*self.graph.router.get(name).ok_or_else(||invalid(format!("unknown router function {name}")))?;
        Ok(self.eval(id,[x,y,z]))
    }
    pub fn aquifer(&mut self,name:&str,x:i32,y:i32,z:i32)->AssetResult<f32>{
        let id=*self.graph.aquifers.get(name).ok_or_else(||invalid(format!("unknown aquifer function {name}")))?;
        Ok(self.eval(id,[x,y,z]))
    }
    fn axis_key(&self,id:DensityNodeId,mut p:[i32;3])->[i32;3]{
        let mask=self.graph.nodes[id].axes;
        for (i,v) in p.iter_mut().enumerate(){if mask&(1<<i)==0{*v=0;}}
        p
    }
    fn vertex(&mut self,id:DensityNodeId,p:[i32;3])->f32{
        let key=(id,self.axis_key(id,p));
        if let Some(&v)=self.corners.get(&key){return v;}
        let result=self.eval(id,p);self.corners.insert(key,result);result
    }
    fn eval(&mut self,id:DensityNodeId,p:[i32;3])->f32{
        let op=&self.graph.nodes[id].op;
        match op{
            CompiledDensityOp::Constant(v)=>*v,
            CompiledDensityOp::Beardifier=>self.beardifier.map_or(0.0,|b|b.sample(p[0],p[1],p[2])),
            CompiledDensityOp::Unary(op,a)=>{
                let v=self.eval(*a,p);
                match op{
                    DensityUnary::Abs=>v.abs(),DensityUnary::Cube=>v*v*v,
                    DensityUnary::HalfNegative=>if v<0.0{v*0.5}else{v},
                    DensityUnary::Log=>f64::from(v).ln() as f32,DensityUnary::Negate=>-v,
                    DensityUnary::QuarterNegative=>if v<0.0{v*0.25}else{v},
                    DensityUnary::Reciprocal=>1.0/v,
                    DensityUnary::Sign=>if v.is_nan()||v==0.0{v}else{v.signum()},
                    DensityUnary::Sqrt=>v.sqrt(),DensityUnary::Square=>v*v,
                    DensityUnary::Squeeze=>{let q=density_clamp(v,-1.0,1.0);q/2.0-q*q*q/24.0},
                }
            }
            CompiledDensityOp::Binary(op,a,b)=>{
                let a=self.eval(*a,p);let b=self.eval(*b,p);
                match op{
                    DensityBinary::Add=>a+b,DensityBinary::Sub=>a-b,DensityBinary::Mul=>a*b,
                    DensityBinary::Div=>a/b,DensityBinary::Min=>density_min(a,b),DensityBinary::Max=>density_max(a,b),
                    DensityBinary::Pow=>f64::from(a).powf(f64::from(b)) as f32,
                }
            }
            CompiledDensityOp::Round(mode,a,b)=>{
                let v=self.eval(*a,p);let m=self.eval(*b,p);
                if m==0.0{v}else{density_round(v/m,*mode)*m}
            }
            CompiledDensityOp::Cache(input)=>{
                let key=(id,self.axis_key(id,p));
                if let Some(&v)=self.cache.get(&key){return v;}
                let v=self.eval(*input,p);self.cache.insert(key,v);v
            }
            CompiledDensityOp::Clamp{input,min,max}=>density_clamp(self.eval(*input,p),*min,*max),
            CompiledDensityOp::Range{input,min,max,inside,outside}=>{
                let q=self.eval(*input,p);
                let chosen=if q>=*min&&q<*max{*inside}else{*outside};
                self.eval(chosen,p)
            }
            CompiledDensityOp::Intervals{input,thresholds,choices}=>{
                let q=self.eval(*input,p);
                let i=thresholds.iter().position(|&t|q<t).unwrap_or(thresholds.len());
                self.eval(choices[i],p)
            }
            CompiledDensityOp::Lerp{alpha,first,second}=>{
                let t=self.eval(*alpha,p);
                if t==0.0{return self.eval(*first,p);}
                if t==1.0{return self.eval(*second,p);}
                lerp_f32(t,self.eval(*first,p),self.eval(*second,p))
            }
            CompiledDensityOp::Spline{coordinate,knots}=>{
                let x=self.eval(*coordinate,p);
                let i=knots.partition_point(|k|k.location<=x);
                if i==0||i==knots.len(){
                    let k=&knots[if i==0{0}else{i-1}];let v=self.eval(k.value,p);
                    if k.derivative==0.0{v}else{v+k.derivative*(x-k.location)}
                }else{
                    let a=&knots[i-1];let b=&knots[i];let width=b.location-a.location;let t=(x-a.location)/width;
                    let va=self.eval(a.value,p);let vb=self.eval(b.value,p);
                    let correction_a=a.derivative*width-(vb-va);
                    let correction_b=-b.derivative*width+(vb-va);
                    lerp_f32(t,va,vb)+t*(1.0-t)*lerp_f32(t,correction_a,correction_b)
                }
            }
            CompiledDensityOp::Gradient{axis,from,to,start,slope,tiling}=>{
                let raw=p[*axis];let range=to.wrapping_sub(*from);
                let offset=match tiling{
                    DensityTiling::Clamp=>raw.clamp((*from).min(*to),(*from).max(*to)).wrapping_sub(*from),
                    DensityTiling::Repeat=>density_floor_mod(raw.wrapping_sub(*from),range),
                    DensityTiling::MirroredRepeat=>{
                        let x=raw.wrapping_sub(*from);let r=density_floor_mod(x,range);
                        let cycle=x.wrapping_sub(r).wrapping_div(range);
                        if cycle&1==0{r}else{range.wrapping_sub(r)}
                    }
                };
                *start+offset as f32**slope
            }
            CompiledDensityOp::Slice{input,axis,coordinate}=>{let mut q=p;q[*axis] = *coordinate;self.eval(*input,q)}
            CompiledDensityOp::FindTop{density,upper,lower,cell}=>{
                let upper=self.eval(*upper,p);
                let mut y=((upper/(*cell as f32)).floor() as i32).wrapping_mul(*cell);
                if y<=*lower{return *lower as f32;}
                while y>=*lower{
                    if self.eval(*density,[p[0],y,p[2]])>0.0{return y as f32;}
                    if let Some(next)=y.checked_sub(*cell){y=next;}else{break;}
                }
                *lower as f32
            }
            CompiledDensityOp::Interpolate{input,cell}=>{
                let r:[i32;3]=std::array::from_fn(|i|p[i].rem_euclid(cell[i]));
                if r==[0,0,0]{return self.vertex(*input,p);}
                let base:[i32;3]=std::array::from_fn(|i|p[i].wrapping_sub(r[i]));
                let t:[f32;3]=std::array::from_fn(|i|r[i] as f32/cell[i] as f32);
                let mut plane=[0.0f32;2];
                for (z, plane_value) in plane.iter_mut().enumerate(){
                    let mut row=[0.0f32;2];
                    for (y, row_value) in row.iter_mut().enumerate(){
                        let q=[base[0],base[1].wrapping_add(y as i32*cell[1]),base[2].wrapping_add(z as i32*cell[2])];
                        let a=self.vertex(*input,q);let b=self.vertex(*input,[q[0].wrapping_add(cell[0]),q[1],q[2]]);
                        *row_value=lerp_f32(t[0],a,b);
                    }
                    *plane_value=lerp_f32(t[1],row[0],row[1]);
                }
                lerp_f32(t[2],plane[0],plane[1])
            }
            CompiledDensityOp::Noise{noise,xz,y,shift}=>{
                let mut q=[f64::from(p[0])**xz,f64::from(p[1])**y,f64::from(p[2])**xz];
                for i in 0..3{if let Some(s)=shift[i]{q[i]+=f64::from(self.eval(s,p));}}
                self.graph.noises[*noise].sample(q[0],q[1],q[2])
            }
            CompiledDensityOp::Shift{noise,mode}=>{
                let x=f64::from(p[0])*0.25;let y=f64::from(p[1])*0.25;let z=f64::from(p[2])*0.25;
                let q=match mode{DensityShift::All=>[x,y,z],DensityShift::A=>[x,0.0,z],DensityShift::B=>[z,x,0.0]};
                self.graph.noises[*noise].sample(q[0],q[1],q[2])*4.0
            }
            CompiledDensityOp::Blended(n)=>self.graph.blended[*n].sample(p[0],p[1],p[2]),
            CompiledDensityOp::EndIslands=>self.graph.end.sample(p[0],p[2]),
            CompiledDensityOp::Distance{point,metric}=>{
                let [x,y,z]=std::array::from_fn(|i|point[i].wrapping_sub(p[i]) as f32);
                match metric{DensityDistance::Euclidean=>(x*x+y*y+z*z).sqrt(),DensityDistance::Squared=>x*x+y*y+z*z,DensityDistance::Manhattan=>x.abs()+y.abs()+z.abs(),DensityDistance::Chebyshev=>x.abs().max(y.abs()).max(z.abs())}
            }
        }
    }
}

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
struct AquiferFluidStatus{level:i32,state:u32}
impl AquiferFluidStatus{
    fn at(self,y:i32,air:u32)->u32{if y<self.level{self.state}else{air}}
}
/// A solid outcome means density/pressure selected the default solid block,
/// not a missing result. Fluid update indicates an actual boundary witness;
/// any future runtime caller must schedule the corresponding native update.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct AquiferSample{pub block_override:Option<u32>,pub schedule_fluid_update:bool}
impl AquiferSample{
    fn solid()->Self{Self{block_override:None,schedule_fluid_update:false}}
    fn fluid(state:u32,schedule_fluid_update:bool)->Self{Self{block_override:Some(state),schedule_fluid_update}}
}
#[derive(Debug)]
pub struct NoiseBasedAquifer{
    random:WorldgenRandomFactory,sea:i32,air:u32,water:u32,lava:u32,
    start:[i32;2],size:[i32;2],skip_above:i32,
    positions:BTreeMap<[i32;3],[i32;3]>,
    statuses:BTreeMap<[i32;3],AquiferFluidStatus>,
    surfaces:BTreeMap<[i32;2],i32>,
}
const AQUIFER_DRY_LEVEL:i32=-(((1i32<<12)-32)/2)*16;
const AQUIFER_SURFACE_OFFSETS:[[i32;2];13]=[[0,0],[-2,-1],[-1,-1],[0,-1],[1,-1],[-3,0],[-2,0],[-1,0],[1,0],[-2,1],[-1,1],[0,1],[1,1]];
fn aq_similarity(a:i32,b:i32)->f64{1.0-f64::from(b-a)/25.0}
fn aq_coords(cx:i32,cz:i32)->AssetResult<[i32;2]>{
    // Exact game coordinate packing limits: horizontal 26 bits signed;
    // leave room for the neighbouring surface-sampling grid.
    let x=cx.checked_mul(16).ok_or_else(||invalid("chunk x overflow"))?;
    let z=cz.checked_mul(16).ok_or_else(||invalid("chunk z overflow"))?;
    checked((-30_000_000..=29_999_984).contains(&x)&&(-30_000_000..=29_999_984).contains(&z),"chunk outside vanilla horizontal limit")?;
    Ok([x,z])
}
impl NoiseBasedAquifer{
    pub fn for_chunk(assets:&WorldgenAssets,seed:i64,chunk_x:i32,chunk_z:i32,density:&mut DensityCursor<'_>)->AssetResult<Self>{
        Self::for_bounds(assets,seed,aq_coords(chunk_x,chunk_z)?,[16,16],density)
    }
    fn for_column(assets:&WorldgenAssets,seed:i64,x:i32,z:i32,density:&mut DensityCursor<'_>)->AssetResult<Self>{
        aq_coords(x.div_euclid(16),z.div_euclid(16))?;
        Self::for_bounds(assets,seed,[x,z],[1,1],density)
    }
    fn for_bounds(assets:&WorldgenAssets,seed:i64,start:[i32;2],size:[i32;2],density:&mut DensityCursor<'_>)->AssetResult<Self>{
        let settings=assets.noise_settings.get("minecraft:overworld").ok_or_else(||invalid("missing overworld settings"))?;
        let air=json_default_state(&Value::String("minecraft:air".into()),&assets.transforms)?;
        let lava=json_default_state(&Value::String("minecraft:lava".into()),&assets.transforms)?;
        let water=json_default_state(&Value::String("minecraft:water".into()),&assets.transforms)?;
        checked(water==settings.default_fluid,"unexpected overworld default fluid")?;
        let mut self_=Self{random:WorldgenRandomFactory::from_world_seed(seed).named_factory("minecraft:aquifer"),sea:settings.sea_level,air,water,lava,start,size,skip_above:0,positions:BTreeMap::new(),statuses:BTreeMap::new(),surfaces:BTreeMap::new()};
        let min_x=(start[0]-5).div_euclid(16)*16;
        let min_z=(start[1]-5).div_euclid(16)*16;
        let max_x=((start[0]+size[0]-1-5).div_euclid(16)+1)*16+9;
        let max_z=((start[1]+size[1]-1-5).div_euclid(16)+1)*16+9;
        let mut max=i32::MIN;
        for qz in min_z.div_euclid(4)..=max_z.div_euclid(4){
            for qx in min_x.div_euclid(4)..=max_x.div_euclid(4){max=max.max(self_.surface(density,qx*4,qz*4)?);}
        }
        self_.skip_above=((max+8+12).div_euclid(12)-1)*12+10;
        Ok(self_)
    }
    fn global(&self,y:i32)->AquiferFluidStatus{
        if y<(-54).min(self.sea){AquiferFluidStatus{level:-54,state:self.lava}}else{AquiferFluidStatus{level:self.sea,state:self.water}}
    }
    fn surface(&mut self,density:&mut DensityCursor<'_>,x:i32,z:i32)->AssetResult<i32>{
        let key=[x.div_euclid(4)*4,z.div_euclid(4)*4];
        if let Some(&v)=self.surfaces.get(&key){return Ok(v);}
        let value=density.aquifer("surface_level",key[0],0,key[1])?;
        checked(value.is_finite(),"nonfinite aquifer surface density")?;
        let v=value.floor() as i32;
        self.surfaces.insert(key,v);Ok(v)
    }
    fn position(&mut self,grid:[i32;3])->[i32;3]{
        if let Some(&pos)=self.positions.get(&grid){return pos;}
        let mut r=self.random.at(grid[0],grid[1],grid[2]);
        let p=[grid[0]*16+r.bounded_nonzero(10) as i32,grid[1]*12+r.bounded_nonzero(9) as i32,grid[2]*16+r.bounded_nonzero(10) as i32];
        self.positions.insert(grid,p);p
    }
    fn status(&mut self,density:&mut DensityCursor<'_>,grid:[i32;3])->AssetResult<AquiferFluidStatus>{
        if let Some(&s)=self.statuses.get(&grid){return Ok(s);}
        let [x,y,z]=self.position(grid);let global=self.global(y);
        let mut min_surface=i32::MAX;let mut fluid_near=false;
        for [dx,dz] in AQUIFER_SURFACE_OFFSETS{
            let sx=x+dx*16;let sz=z+dz*16;
            let surface=self.surface(density,sx,sz)?;
            let adjusted=surface+8;let center=dx==0&&dz==0;
            if center&&y-12>adjusted {self.statuses.insert(grid,global);return Ok(global);}
            let overlaps=y+12>adjusted;
            if overlaps||center{
                let candidate=self.global(adjusted);
                if candidate.at(adjusted,self.air)!=self.air{
                    if center{fluid_near=true;}
                    if overlaps{self.statuses.insert(grid,candidate);return Ok(candidate);}
                }
            }
            min_surface=min_surface.min(surface);
        }
        let level=if density.aquifer("exclusion",x,y,z)?>0.0{AQUIFER_DRY_LEVEL}else{
            let depth=min_surface+8-y;
            let factor=if fluid_near{1.0-(f64::from(depth)/64.0).clamp(0.0,1.0)}else{0.0};
            let flooded=f64::from(density.aquifer("fluid_level_floodedness",x,y,z)?).clamp(-1.0,1.0);
            let t=1.0-factor;
            let full=-0.3+t*(0.8-(-0.3));let partial=-0.8+t*(0.4-(-0.8));
            if flooded-full>0.0{global.level}else if flooded-partial>0.0{
                let gx=x.div_euclid(16);let gy=y.div_euclid(40);let gz=z.div_euclid(16);
                let spread=f64::from(density.aquifer("fluid_level_spread",gx,gy,gz)?*10.0);
                min_surface.min(gy*40+20+(spread/3.0).floor() as i32*3)
            }else{AQUIFER_DRY_LEVEL}
        };
        let mut state=global.state;
        if level<=-10&&level!=AQUIFER_DRY_LEVEL&&state!=self.lava
            &&f64::from(density.aquifer("lava",x.div_euclid(64),y.div_euclid(40),z.div_euclid(64))?).abs()>0.3{
            state=self.lava;
        }
        let result=AquiferFluidStatus{level,state};self.statuses.insert(grid,result);Ok(result)
    }
    fn pressure(&self,density:&mut DensityCursor<'_>,p:[i32;3],barrier:&mut Option<f64>,a:AquiferFluidStatus,b:AquiferFluidStatus)->AssetResult<f64>{
        let [x,y,z]=p;let xfluid=a.at(y,self.air);let yfluid=b.at(y,self.air);
        if (xfluid==self.lava&&yfluid==self.water)||(xfluid==self.water&&yfluid==self.lava){return Ok(2.0);}
        let diff=(a.level-b.level).abs();
        if diff==0{return Ok(0.0);}
        let center=0.5*f64::from(a.level+b.level);
        let relative=f64::from(y)+0.5-center;
        let overlap=f64::from(diff)/2.0-relative.abs();
        let value=if relative>0.0{if overlap>0.0{overlap/1.5}else{overlap/2.5}}else{
            let v=3.0+overlap;if v>0.0{v/3.0}else{v/10.0}
        };
        let noise=if !(-2.0..=2.0).contains(&value){0.0}else if let Some(noise)=*barrier{noise}else{
            let noise=f64::from(density.aquifer("barrier",x,y,z)?);*barrier=Some(noise);noise
        };
        Ok(2.0*(noise+value))
    }
    pub fn compute(&mut self,density:&mut DensityCursor<'_>,x:i32,y:i32,z:i32,value:f32)->AssetResult<AquiferSample>{
        checked((self.start[0]..self.start[0]+self.size[0]).contains(&x)&&(self.start[1]..self.start[1]+self.size[1]).contains(&z)&&(-64..320).contains(&y)&&value.is_finite(),"aquifer sample outside chunk or nonfinite density")?;
        if value>0.0{return Ok(AquiferSample::solid());}
        let global=self.global(y).at(y,self.air);
        if y>self.skip_above||global==self.lava{return Ok(AquiferSample::fluid(global,false));}
        let base=[(x-5).div_euclid(16),(y+1).div_euclid(12),(z-5).div_euclid(16)];
        let mut best=[(i32::MAX,[0i32;3]);4];
        for dx in 0..=1{for dy in -1..=1{for dz in 0..=1{
            let grid=[base[0]+dx,base[1]+dy,base[2]+dz];
            let pos=self.position(grid);let [a,b,c]=[pos[0]-x,pos[1]-y,pos[2]-z];let d=a*a+b*b+c*c;
            // Equality chooses the later reference traversal cell.
            if let Some(i)=best.iter().position(|q|d<=q.0){
                for j in (i+1..4).rev(){best[j]=best[j-1];}
                best[i]=(d,grid);
            }
        }}}
        let a=self.status(density,best[0].1)?;let sim12=aq_similarity(best[0].0,best[1].0);
        let state=a.at(y,self.air);let flow_threshold=aq_similarity(10*10,12*12);
        if sim12<=0.0{
            let schedule=sim12>=flow_threshold&&a!=self.status(density,best[1].1)?;
            return Ok(AquiferSample::fluid(state,schedule));
        }
        if state==self.water&&self.global(y-1).at(y-1,self.air)==self.lava{return Ok(AquiferSample::fluid(state,true));}
        let mut barrier=None;let p=[x,y,z];let value=f64::from(value);
        let b=self.status(density,best[1].1)?;
        if value+sim12*self.pressure(density,p,&mut barrier,a,b)?>0.0{return Ok(AquiferSample::solid());}
        let c=self.status(density,best[2].1)?;
        let sim13=aq_similarity(best[0].0,best[2].0);
        if sim13>0.0&&value+sim12*sim13*self.pressure(density,p,&mut barrier,a,c)?>0.0{return Ok(AquiferSample::solid());}
        let sim23=aq_similarity(best[1].0,best[2].0);
        if sim23>0.0&&value+sim12*sim23*self.pressure(density,p,&mut barrier,b,c)?>0.0{return Ok(AquiferSample::solid());}
        let mut schedule=a!=b||(sim23>=flow_threshold&&b!=c)||(sim13>=flow_threshold&&a!=c);
        if !schedule&&sim13>=flow_threshold&&aq_similarity(best[0].0,best[3].0)>=flow_threshold{schedule=a!=self.status(density,best[3].1)?;}
        Ok(AquiferSample::fluid(state,schedule))
    }
}

#[derive(Debug)]
enum MaterialConditionNode{
    AboveSurface,Biome(BTreeSet<String>),Hole,Steep,Temperature,
    Noise{noise:String,min:f64,max:f64,three_d:bool},
    StoneDepth{ceiling:bool,offset:i32,add_depth:bool,secondary:i32},
    Water{add_depth:bool,offset:i32,multiplier:i32},
    Y{add_depth:bool,anchor:i32,multiplier:i32},
    Vertical{true_y:i32,false_y:i32,random:DimensionRandomFactory},
    Not(Box<MaterialConditionNode>),
}
#[derive(Debug)]
enum MaterialRuleNode{
    Block(u32),Bands,Sequence(Vec<MaterialRuleNode>),
    Conditional{condition:MaterialConditionNode,rule:Box<MaterialRuleNode>},
    Ore{density:String,richness:String,gap:String,raw_chance:f32,ore:u32,raw:u32,filler:u32},
}
#[derive(Debug)]
struct MaterialCompiler<'a>{
    assets:&'a WorldgenAssets,random:DimensionRandomFactory,
    min_y:i32,height:i32,visiting:BTreeSet<(String,String)>,
}
fn material_block(assets:&WorldgenAssets,name:&Value)->AssetResult<u32>{
    if name.is_string(){return json_default_state(name,&assets.transforms);}
    let o=object(name)?;
    let id=id(get(o,"id")?)?;
    let mut properties=BTreeMap::new();
    if let Some(v)=o.get("properties"){for (k,v) in object(v)?{properties.insert(k.clone(),string(v)?);}}
    assets.transforms.resolve_exact(&crate::block_props::ExactBlockState{name:id,properties}).ok_or_else(||invalid("material result block state absent from pinned registry"))
}
impl MaterialCompiler<'_>{
    fn get_ref(&self,registry:&str,name:&str)->AssetResult<&Value>{
        self.assets.registries.get(registry).and_then(|r|r.get(name)).ok_or_else(||invalid(format!("missing {registry} reference {name}")))
    }
    fn anchor(&self,v:&Value)->AssetResult<i32>{
        let o=object(v)?;checked(o.len()==1,"vertical anchor must have a single key")?;
        if let Some(n)=o.get("absolute"){int(n)}
        else if let Some(n)=o.get("above_bottom"){self.min_y.checked_add(int(n)?).ok_or_else(||invalid("anchor overflow"))}
        else if let Some(n)=o.get("below_top"){(self.min_y+self.height-1).checked_sub(int(n)?).ok_or_else(||invalid("anchor overflow"))}
        else{Err(invalid("unknown vertical anchor"))}
    }
    fn condition(&mut self,v:&Value)->AssetResult<MaterialConditionNode>{
        if v.is_string(){
            let name=id(v)?;let key=("material_condition".to_owned(),name.clone());
            checked(self.visiting.insert(key.clone()),"material condition reference cycle")?;
            let value=self.get_ref("material_condition",&name)?.clone();
            let node=self.condition(&value)?;self.visiting.remove(&key);return Ok(node);
        }
        let o=object(v)?;let t=id(get(o,"type")?)?;
        let n=|k|int(get(o,k)?);let b=|k|boolean(get(o,k)?);
        Ok(match t.as_str(){
            "minecraft:above_preliminary_surface"=>MaterialConditionNode::AboveSurface,
            "minecraft:temperature"=>MaterialConditionNode::Temperature,
            "minecraft:hole"=>MaterialConditionNode::Hole,
            "minecraft:steep"=>MaterialConditionNode::Steep,
            "minecraft:biome"=>{
                let holder=holder_set(get(o,"biome_is")?)?;
                let ids=match holder{HolderSet::Ids(ids)=>ids,HolderSet::Tag(tag)=>self.assets.biome_tags.get(tag.strip_prefix('#').unwrap_or(&tag)).ok_or_else(||invalid(format!("missing material biome tag {tag}")))?.iter().cloned().collect()};
                for name in &ids{checked(self.assets.biomes.contains_key(name),"material condition unknown biome")?;}
                MaterialConditionNode::Biome(ids.into_iter().collect())
            }
            "minecraft:noise_threshold"=>{
                let noise=id(get(o,"noise")?)?;checked(self.assets.noises.contains_key(&noise),"unknown material noise")?;
                MaterialConditionNode::Noise{noise,min:num(get(o,"min_threshold")?)?,max:num(get(o,"max_threshold")?)?,three_d:o.get("is_3d").map(boolean).transpose()?.unwrap_or(false)}
            }
            "minecraft:stone_depth"=>{
                let ceiling=match strv(get(o,"surface_type")?)?{"floor"=>false,"ceiling"=>true,other=>return Err(invalid(format!("invalid stone depth surface {other}")))};
                MaterialConditionNode::StoneDepth{ceiling,offset:n("offset")?,add_depth:b("add_surface_depth")?,secondary:n("secondary_depth_range")?}
            }
            "minecraft:water"=>MaterialConditionNode::Water{add_depth:b("add_stone_depth")?,offset:n("offset")?,multiplier:n("surface_depth_multiplier")?},
            "minecraft:y_above"=>MaterialConditionNode::Y{add_depth:b("add_stone_depth")?,anchor:self.anchor(get(o,"anchor")?)?,multiplier:n("surface_depth_multiplier")?},
            "minecraft:vertical_gradient"=>{
                let true_y=self.anchor(get(o,"true_at_and_below")?)?;let false_y=self.anchor(get(o,"false_at_and_above")?)?;
                let name=id(get(o,"random_name")?)?;
                MaterialConditionNode::Vertical{true_y,false_y,random:self.random.named_factory(&name)}
            }
            "minecraft:not"=>MaterialConditionNode::Not(Box::new(self.condition(get(o,"invert")?)?)),
            other=>return Err(invalid(format!("unknown material condition {other}"))),
        })
    }
    fn rule(&mut self,v:&Value)->AssetResult<MaterialRuleNode>{
        if v.is_string(){
            let name=id(v)?;let key=("material_rule".to_owned(),name.clone());
            checked(self.visiting.insert(key.clone()),"material rule reference cycle")?;
            let value=self.get_ref("material_rule",&name)?.clone();
            let rule=self.rule(&value)?;self.visiting.remove(&key);return Ok(rule);
        }
        let o=object(v)?;let t=id(get(o,"type")?)?;
        Ok(match t.as_str(){
            "minecraft:block"=>MaterialRuleNode::Block(material_block(self.assets,get(o,"result_state")?)?),
            "minecraft:bandlands"=>MaterialRuleNode::Bands,
            "minecraft:sequence"=>MaterialRuleNode::Sequence(arr(get(o,"sequence")?)?.iter().map(|r|self.rule(r)).collect::<AssetResult<Vec<_>>>()?),
            "minecraft:condition"=>MaterialRuleNode::Conditional{condition:self.condition(get(o,"if_true")?)?,rule:Box::new(self.rule(get(o,"then_run")?)?)},
            "minecraft:ore_vein"=>{
                let density=id(get(o,"density")?)?;let richness=id(get(o,"richness")?)?;let gap=id(get(o,"filler_gap")?)?;
                for name in [&density,&richness,&gap]{checked(self.assets.densities.contains_key(name),"material ore density reference absent")?;}
                let raw_chance=density_float(num(get(o,"raw_ore_chance")?)?)?;
                checked((0.0..=1.0).contains(&raw_chance),"ore raw chance outside codec")?;
                MaterialRuleNode::Ore{density,richness,gap,raw_chance,ore:material_block(self.assets,get(o,"ore_block")?)?,raw:material_block(self.assets,get(o,"raw_ore_block")?)?,filler:material_block(self.assets,get(o,"filler_block")?)?}
            }
            other=>return Err(invalid(format!("unknown material rule {other}"))),
        })
    }
}
#[derive(Debug)]
struct LegacyBiomeTemperatures{temperature:EndIslandNoise,info:EndIslandNoise,frozen:[EndIslandNoise;3]}
impl LegacyBiomeTemperatures{
    fn new()->Self{
        let mut frozen=EndIslandNoise::legacy_state(3456);
        Self{temperature:EndIslandNoise::from_legacy_state(&mut EndIslandNoise::legacy_state(1234)),info:EndIslandNoise::from_legacy_state(&mut EndIslandNoise::legacy_state(2345)),frozen:std::array::from_fn(|_|EndIslandNoise::from_legacy_state(&mut frozen))}
    }
    fn temperature(&self,biome:&BiomeDefinition,x:i32,y:i32,z:i32,sea:i32)->AssetResult<f32>{
        let mut v=biome.temperature as f32;
        match biome.temperature_modifier.as_deref(){
            None|Some("none")=>{},
            Some("frozen")=>{
                let fx=f64::from(x);let fz=f64::from(z);
                let mut f=0.0f32;
                for (i,n) in self.frozen.iter().enumerate(){let freq=[1.0,0.5,0.25][i];let amp=[0.14285715f32,0.2857143f32,0.5714286f32][i];f+=amp*n.simplex(fx*0.05*freq,fz*0.05*freq);}
                if f64::from(f*7.0)+f64::from(self.info.simplex(fx*0.2,fz*0.2))<0.3&&self.info.simplex(fx*0.09,fz*0.09)<0.8{v=0.2;}
            }
            Some(other)=>return Err(invalid(format!("unknown biome temperature modifier {other}"))),
        }
        let threshold=sea+17;
        if y>threshold{
            let n=self.temperature.simplex(f64::from(x as f32/8.0),f64::from(z as f32/8.0))*8.0;
            v-=(n+y as f32-threshold as f32)*0.05/40.0;
        }
        Ok(v)
    }
}
#[derive(Debug)]
pub struct DimensionMaterialProgram{
    root:MaterialRuleNode,random:DimensionRandomFactory,noises:BTreeMap<String,NamedWorldgenNoise>,bands:[u32;192],
    ore_random:DimensionRandomFactory,temperature:LegacyBiomeTemperatures,sea:i32,ice:u32,snow:u32,
}
/// Actual MaterialRuleContext column and point quantities. Use the sampled
/// biome and the current dimension's heightmap/solid-depth/fluid data.
/// water_height=i32::MIN means there is no fluid above the point.
#[derive(Debug)]
pub struct DimensionMaterialPoint<'a>{
    pub pos:[i32;3],pub above:i32,pub below:i32,pub water_height:i32,pub surface_depth:i32,pub secondary:f64,
    pub min_surface:i32,pub gradient_x:i32,pub gradient_z:i32,pub biome:&'a str,
}
type MaterialPoint<'a>=DimensionMaterialPoint<'a>;
type MaterialProgram=DimensionMaterialProgram;
impl DimensionMaterialProgram{
    fn from_assets(assets:&WorldgenAssets,seed:i64)->AssetResult<Self>{
        Self::for_dimension(assets,"minecraft:overworld",seed)
    }
    /// Compile the pinned dimension's material rule registry. Vertical
    /// anchors use noise generation height, not the dimension's physical
    /// storage height (Nether/End physically 256; noise 128).
    pub fn for_dimension(assets:&WorldgenAssets,noise_settings_id:&str,seed:i64)->AssetResult<Self>{
        let settings=assets.noise_settings.get(noise_settings_id).ok_or_else(||invalid(format!("missing material settings {noise_settings_id}")))?;
        let random=DimensionRandomFactory::from_world_seed(seed,settings.legacy_random_source);
        let mut compiler=MaterialCompiler{assets,random,min_y:settings.min_y,height:settings.height,visiting:BTreeSet::new()};
        let root=compiler.rule(&settings.material_rule)?;
        let mut noises=BTreeMap::new();
        for id in assets.noises.keys(){noises.insert(id.clone(),NamedWorldgenNoise::from_dimension_assets(assets,random,id,None)?);}
        let block=|name:&str|material_block(assets,&Value::String(format!("minecraft:{name}")));
        let mut bands=[block("terracotta")?;192];
        let orange=block("orange_terracotta")?;let white=block("white_terracotta")?;let light_gray=block("light_gray_terracotta")?;
        let mut rng=random.random_for_hash("minecraft:clay_bands");
        let mut i=0usize;
        while i<bands.len(){i+=rng.bounded_nonzero(5) as usize+1;if i<bands.len(){bands[i]=orange;}i+=1;}
        for (min,state) in [(1,block("yellow_terracotta")?),(2,block("brown_terracotta")?),(1,block("red_terracotta")?)]{
            let count=6+rng.bounded_nonzero(10);
            for _ in 0..count{let width=min+rng.bounded_nonzero(3) as usize;let start=rng.bounded_nonzero(bands.len() as u32) as usize;let len=bands.len();bands[start..(start+width).min(len)].fill(state);}
        }
        let count=9+rng.bounded_nonzero(7);let mut i=0usize;
        for _ in 0..count{
            if i>=bands.len(){break;}
            bands[i]=white;
            if i>1&&rng.next_long()&1!=0{bands[i-1]=light_gray;}
            if i+1<bands.len()&&rng.next_long()&1!=0{bands[i+1]=light_gray;}
            i+=4+rng.bounded_nonzero(16) as usize;
        }
        Ok(Self{root,random,noises,bands,ore_random:random.named_factory("minecraft:ore"),temperature:LegacyBiomeTemperatures::new(),sea:settings.sea_level,ice:block("packed_ice")?,snow:block("snow_block")?})
    }
    fn noise(&self,id:&str,x:f64,y:f64,z:f64)->AssetResult<f32>{
        Ok(self.noises.get(id).ok_or_else(||invalid(format!("missing seeded material noise {id}")))?.sample(x,y,z))
    }
    pub fn surface_depth(&self,x:i32,z:i32)->AssetResult<i32>{
        Ok((f64::from(self.noise("minecraft:surface",f64::from(x),0.0,f64::from(z))?)*2.75+3.0+self.random.at(x,0,z).next_double()*0.25) as i32)
    }
    pub fn surface_secondary(&self,x:i32,z:i32)->AssetResult<f64>{
        Ok(f64::from(self.noise("minecraft:surface_secondary",f64::from(x),0.0,f64::from(z))?))
    }
    pub fn min_surface_level(&self,d:&mut DensityCursor<'_>,x:i32,z:i32,surface_depth:i32)->AssetResult<i32>{
        let level=d.router("chunk_surface_level",x,0,z)?;
        checked(level.is_finite(),"nonfinite preliminary surface")?;
        (level.floor() as i32).checked_add(surface_depth).and_then(|y|y.checked_sub(8)).ok_or_else(||invalid("minimum surface overflow"))
    }
    pub fn sample_column_point(&self,assets:&WorldgenAssets,d:&mut DensityCursor<'_>,point:&DimensionMaterialPoint<'_>)->AssetResult<Option<u32>>{
        checked(point.secondary.is_finite()&&assets.biomes.contains_key(point.biome),"invalid material point")?;
        self.eval(&self.root,point,assets,d)
    }
    fn condition(&self,condition:&MaterialConditionNode,point:&MaterialPoint<'_>,assets:&WorldgenAssets)->AssetResult<bool>{
        let [x,y,z]=point.pos;
        Ok(match condition{
            MaterialConditionNode::AboveSurface=>y>=point.min_surface,
            MaterialConditionNode::Biome(set)=>set.contains(point.biome),
            MaterialConditionNode::Hole=>point.surface_depth<=0,
            MaterialConditionNode::Steep=>point.gradient_x<=-4||point.gradient_z>=4,
            MaterialConditionNode::Temperature=>{
                let biome=assets.biomes.get(point.biome).ok_or_else(||invalid("material temperature unknown biome"))?;
                self.temperature.temperature(biome,x,y,z,self.sea)?<0.15
            }
            MaterialConditionNode::Noise{noise,min,max,three_d}=>{
                let v=f64::from(self.noise(noise,f64::from(x),if *three_d{f64::from(y)}else{0.0},f64::from(z))?);v>=*min&&v<=*max
            }
            MaterialConditionNode::StoneDepth{ceiling,offset,add_depth,secondary}=>{
                let d=if *ceiling{point.below}else{point.above};
                let depth=if *add_depth{point.surface_depth}else{0};
                let extra=if *secondary==0{0}else{((point.secondary+1.0)/2.0*f64::from(*secondary)) as i32};
                d<=1+offset+depth+extra
            }
            MaterialConditionNode::Water{add_depth,offset,multiplier}=>point.water_height==i32::MIN||y+(if *add_depth{point.above}else{0})>=point.water_height+offset+point.surface_depth*multiplier,
            MaterialConditionNode::Y{add_depth,anchor,multiplier}=>y+(if *add_depth{point.above}else{0})>=anchor+point.surface_depth*multiplier,
            MaterialConditionNode::Vertical{true_y,false_y,random}=>{
                if y<=*true_y{true}else if y>=*false_y{false}else{
                    let prob=1.0-(f64::from(y-true_y)/f64::from(false_y-true_y));f64::from(random.at(x,y,z).next_float())<prob
                }
            }
            MaterialConditionNode::Not(inner)=>!self.condition(inner,point,assets)?,
        })
    }
    fn eval(&self,rule:&MaterialRuleNode,point:&MaterialPoint<'_>,assets:&WorldgenAssets,d:&mut DensityCursor<'_>)->AssetResult<Option<u32>>{
        let [x,y,z]=point.pos;
        Ok(match rule{
            MaterialRuleNode::Block(id)=>Some(*id),
            MaterialRuleNode::Bands=>{
                let n=self.noise("minecraft:clay_bands_offset",f64::from(x),0.0,f64::from(z))?*4.0;
                let offset=(f64::from(n)+0.5).floor() as i32;
                Some(self.bands[(y+offset).rem_euclid(self.bands.len() as i32) as usize])
            }
            MaterialRuleNode::Sequence(rules)=>{
                for r in rules{if let Some(state)=self.eval(r,point,assets,d)?{return Ok(Some(state));}}
                None
            }
            MaterialRuleNode::Conditional{condition,rule}=>if self.condition(condition,point,assets)?{self.eval(rule,point,assets,d)?}else{None},
            MaterialRuleNode::Ore{density,richness,gap,raw_chance,ore,raw,filler}=>{
                let q=d.named(density,x,y,z)?;
                if q<=0.0{None}else{
                    let mut rng=self.ore_random.at(x,y,z);
                    if rng.next_float()>q{None}else if rng.next_float()<d.named(richness,x,y,z)?&&d.named(gap,x,y,z)?<0.0{
                        Some(if rng.next_float()<*raw_chance{*raw}else{*ore})
                    }else{Some(*filler)}
                }
            }
        })
    }
}

fn biome_zoom_seed(seed:i64)->i64{
    let bytes=Sha256::digest(seed.to_le_bytes());
    i64::from_le_bytes([bytes[0],bytes[1],bytes[2],bytes[3],bytes[4],bytes[5],bytes[6],bytes[7]])
}
fn biome_zoom_corner(seed:i64,p:[i32;3])->[i32;3]{
    fn mix(s:i64,n:i64)->i64{s.wrapping_mul(s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407)).wrapping_add(n)}
    fn fiddle(s:i64)->f64{(f64::from(((s>>24).rem_euclid(1024)) as i32)/1024.0-0.5)*0.9}
    let shifted=p.map(|v|v.wrapping_sub(2));
    let base=shifted.map(|v|v>>2);
    let frac=shifted.map(|v|f64::from(v&3)/4.0);
    let mut best=base;let mut distance=f64::INFINITY;
    for i in 0..8{
        let bit=[(i>>2)&1,(i>>1)&1,i&1];
        let corner:[i32;3]=std::array::from_fn(|j|base[j]+bit[j]);
        let mut s=seed;
        for _ in 0..2{for c in corner{s=mix(s,i64::from(c));}}
        let jitter_x=fiddle(s);s=mix(s,seed);let jitter_y=fiddle(s);s=mix(s,seed);let jitter_z=fiddle(s);
        let dx=frac[0]-f64::from(bit[0])+jitter_x;
        let dy=frac[1]-f64::from(bit[1])+jitter_y;
        let dz=frac[2]-f64::from(bit[2])+jitter_z;
        let d=dz*dz+dy*dy+dx*dx;
        if d<distance{distance=d;best=corner;}
    }
    best
}
/// A completed local chunk and exact fluid-boundary marks produced by the
/// noise/aquifer pass. The current DecodedChunk type has no postprocess list,
/// so callers needing native fluid updates should retain this result.
#[derive(Debug)]
pub struct GeneratedOverworldChunk{
    pub chunk:crate::anvil::DecodedChunk,
    pub fluid_updates:BTreeSet<[i32;3]>,
}
pub type WorldgenError=AssetError;
/// Fresh Overworld P0 generation from pinned official 26.3 data. Structures,
/// legacy blending, carvers, features, mobs and runtime publication are
/// intentionally separate passes; this is not a full generated-save parity claim.
#[derive(Debug)]
pub struct OverworldGenerator<'a>{
    assets:&'a WorldgenAssets,seed:i64,zoom_seed:i64,
    graph:CompiledDensityGraph,climate:BiomeClimateTree,materials:MaterialProgram,
    stone:u32,water:u32,
}
struct CarvingCursors<'a, 'density, 'climate>{
    density:&'a mut DensityCursor<'density>,
    climate:&'a mut BiomeClimateCursor<'climate>,
}
struct FrozenOceanColumn{
    x:usize,z:usize,gx:i32,gz:i32,
}
impl<'a> OverworldGenerator<'a>{
    pub fn new(assets:&'a WorldgenAssets,seed:i64)->Result<Self,WorldgenError>{
        let s=assets.noise_settings.get("minecraft:overworld").ok_or_else(||invalid("missing overworld settings"))?;
        checked(s.min_y==-64&&s.height==384&&s.sea_level==63,"overworld shape incompatible with DecodedChunk")?;
        let b=|name:&str|material_block(assets,&Value::String(format!("minecraft:{name}")));
        let stone=b("stone")?;let water=b("water")?;let air=b("air")?;
        checked(stone==s.default_block&&water==s.default_fluid,"official overworld block defaults mismatch")?;
        checked(air==0,"DecodedChunk air index differs from registry")?;
        Ok(Self{assets,seed,zoom_seed:biome_zoom_seed(seed),graph:CompiledDensityGraph::compile_overworld(assets,seed)?,climate:BiomeClimateTree::from_assets(assets)?,materials:MaterialProgram::from_assets(assets,seed)?,stone,water})
    }
    pub fn compiled_density_graph(&self)->&CompiledDensityGraph{&self.graph}
    pub(crate) fn assets(&self)->&WorldgenAssets{self.assets}
    pub(crate) fn seed(&self)->i64{self.seed}
    fn quart_biome(&self,d:&mut DensityCursor<'_>,climate:&mut BiomeClimateCursor<'_>,quart:[i32;3])->AssetResult<String>{
        let [x,y,z]=quart.map(|v|v.wrapping_mul(4));
        let names=["temperature","vegetation","continents","erosion","depth","ridges"];
        let mut values=[0.0f32;6];
        for (i,name) in names.iter().enumerate(){values[i]=d.router(name,x,y,z)?;}
        Ok(climate.find(values)?.to_owned())
    }
    /// Fail closed on invalid coordinates/invalid density rather than return an
    /// unrelated default biome. All ordinary vanilla positions have a name.
    pub fn sample_biome(&self,quart_x:i32,quart_y:i32,quart_z:i32)->Result<&str,WorldgenError>{
        let q=[quart_x,quart_y,quart_z];
        checked(q.iter().all(|v|v.checked_mul(4).is_some()),"quart block-coordinate overflow")?;
        let mut d=self.graph.cursor();let mut climate=self.climate.cursor();
        let [x,y,z]=q.map(|v|v*4);
        let mut values=[0.0f32;6];
        for (i,name) in ["temperature","vegetation","continents","erosion","depth","ridges"].iter().enumerate(){values[i]=d.router(name,x,y,z)?;}
        climate.find(values)
    }
    /// The official non-closest BiomeSource.findBiomeHorizontal scans one
    /// quart square, Z outer/X inner. Preserve that order for reservoir RNG.
    pub(crate) fn preferred_biome_quart_square(&self,origin:[i32;3],radius:i32,preferred:&BTreeSet<String>)->AssetResult<Vec<[i32;3]>>{
        checked(radius>=0,"negative biome search radius")?;
        let [qx,qy,qz]=origin.map(|v|v.div_euclid(4));let radius=radius.div_euclid(4);
        let mut d=self.graph.cursor();let mut climate=self.climate.cursor();let mut result=Vec::new();
        for dz in -radius..=radius{for dx in -radius..=radius{
            let x=qx.checked_add(dx).ok_or_else(||invalid("biome search X overflow"))?;
            let z=qz.checked_add(dz).ok_or_else(||invalid("biome search Z overflow"))?;
            let name=self.quart_biome(&mut d,&mut climate,[x,qy,z])?;
            if preferred.contains(&name){result.push([x.checked_mul(4).ok_or_else(||invalid("biome search X overflow"))?,origin[1],z.checked_mul(4).ok_or_else(||invalid("biome search Z overflow"))?]);}
        }}
        Ok(result)
    }
    /// The official getFirstFreeHeight(WORLD_SURFACE_WG) reads the
    /// actual unblended/no-start single-column noise + aquifer states,
    /// not the low-resolution preliminary-surface router.
    pub fn base_world_surface_y(&self,x:i32,z:i32)->AssetResult<i32>{
        let mut d=self.graph.cursor();
        let mut aquifer=NoiseBasedAquifer::for_column(self.assets,self.seed,x,z,&mut d)?;
        for y in (crate::types::MIN_Y..crate::types::MAX_Y_EXCLUSIVE).rev(){
            let value=d.router("final_density",x,y,z)?;
            let sample=aquifer.compute(&mut d,x,y,z,value)?;
            let block=sample.block_override.unwrap_or(self.stone);
            if !crate::block_props::block_meta(block).is_air(){return Ok(y+1);}
        }
        Ok(crate::types::MIN_Y)
    }
    /// Exact unblended base NoiseColumn for specialized structure
    /// generation-point selection, from minY inclusive to maxY exclusive.
    pub(crate) fn base_noise_column(&self,x:i32,z:i32)->AssetResult<Vec<u32>>{
        let mut d=self.graph.cursor();
        let mut aquifer=NoiseBasedAquifer::for_column(self.assets,self.seed,x,z,&mut d)?;
        let mut out=Vec::with_capacity(crate::types::WORLD_HEIGHT);
        for y in crate::types::MIN_Y..crate::types::MAX_Y_EXCLUSIVE{
            let value=d.router("final_density",x,y,z)?;
            let sample=aquifer.compute(&mut d,x,y,z,value)?;
            out.push(sample.block_override.unwrap_or(self.stone));
        }
        Ok(out)
    }
    /// Native OCEAN_FLOOR_WG first-free height from the same base-noise
    /// column and aquifer as WORLD_SURFACE_WG, using the pinned heightmap
    /// motion predicate rather than treating the water surface as ground.
    pub fn base_ocean_floor_y(&self,x:i32,z:i32)->AssetResult<i32>{
        let mut d=self.graph.cursor();
        let mut aquifer=NoiseBasedAquifer::for_column(self.assets,self.seed,x,z,&mut d)?;
        for y in (crate::types::MIN_Y..crate::types::MAX_Y_EXCLUSIVE).rev(){
            let value=d.router("final_density",x,y,z)?;
            let sample=aquifer.compute(&mut d,x,y,z,value)?;
            let block=sample.block_override.unwrap_or(self.stone);
            let physics=crate::block_props::official_block_physics_26_3(block)
                .ok_or_else(||invalid("missing official base state physics"))?;
            if physics.is_ocean_floor(){return Ok(y+1);}
        }
        Ok(crate::types::MIN_Y)
    }
    /// The GenerationContext column precondition scans all quart Y in
    /// [minY-1,maxY] inclusively, distinct from the final generation-point gate.
    pub(crate) fn biome_column_can_match(&self,x:i32,z:i32,valid:&BTreeSet<String>)->AssetResult<bool>{
        self.biome_range_can_match(x,z,crate::types::MIN_Y-1,crate::types::MAX_Y_EXCLUSIVE-1,valid)
    }
    /// Exact quart interval exclusion for a start whose eventual projection
    /// can have any height in the proven inclusive block range.
    pub(crate) fn biome_range_can_match(&self,x:i32,z:i32,min_y:i32,max_y:i32,valid:&BTreeSet<String>)->AssetResult<bool>{
        checked(min_y<=max_y,"invalid biome height interval")?;
        let mut d=self.graph.cursor();let mut climate=self.climate.cursor();
        for qy in min_y.div_euclid(4)..=max_y.div_euclid(4){
            if valid.contains(&self.quart_biome(&mut d,&mut climate,[x.div_euclid(4),qy,z.div_euclid(4)])?){return Ok(true);}
        }
        Ok(false)
    }
    /// BiomeResolver.getBiomesWithin: all quart samples in the inclusive
    /// block-radius cube, using actual seeded climate and the official tag.
    pub(crate) fn biomes_within_all(&self,p:[i32;3],radius:i32,valid:&BTreeSet<String>)->AssetResult<bool>{
        checked(radius>=0,"negative biome volume radius")?;
        let lo=p.map(|n|n.checked_sub(radius).map(|v|v.div_euclid(4)));
        let hi=p.map(|n|n.checked_add(radius).map(|v|v.div_euclid(4)));
        let [Some(x0),Some(y0),Some(z0)]=lo else{return Err(invalid("biome volume low overflow"));};
        let [Some(x1),Some(y1),Some(z1)]=hi else{return Err(invalid("biome volume high overflow"));};
        let mut d=self.graph.cursor();let mut climate=self.climate.cursor();
        for z in z0..=z1{for x in x0..=x1{for y in y0..=y1{
            if !valid.contains(&self.quart_biome(&mut d,&mut climate,[x,y,z])?){return Ok(false);}
        }}}
        Ok(true)
    }
    pub fn estimate_surface_y(&self,x:i32,z:i32)->Result<i32,WorldgenError>{
        let f=self.graph.cursor().router("chunk_surface_level",x,0,z)?;
        checked(f.is_finite(),"nonfinite preliminary surface")?;Ok(f.floor() as i32)
    }
    fn block_biome(&self,d:&mut DensityCursor<'_>,climate:&mut BiomeClimateCursor<'_>,cache:&mut BTreeMap<[i32;3],String>,p:[i32;3])->AssetResult<String>{
        let q=biome_zoom_corner(self.zoom_seed,p);
        if let Some(s)=cache.get(&q){return Ok(s.clone());}
        // Out-of-region noise biome sampling is clamped to the generated
        // dimension's quart Y range, as ChunkAccess.getNoiseBiome does.
        let clamped=[q[0],q[1].clamp(-16,79),q[2]];
        if let Some(s)=cache.get(&clamped){return Ok(s.clone());}
        let s=self.quart_biome(d,climate,clamped)?;cache.insert(clamped,s.clone());Ok(s)
    }
    pub fn generate_chunk(&self,chunk_x:i32,chunk_z:i32)->Result<crate::anvil::DecodedChunk,WorldgenError>{
        Ok(self.generate_chunk_with_updates(chunk_x,chunk_z)?.chunk)
    }
    pub fn generate_chunk_with_updates(&self,chunk_x:i32,chunk_z:i32)->Result<GeneratedOverworldChunk,WorldgenError>{
        self.generate_chunk_stages(chunk_x,chunk_z,None,false)
    }
    /// Generate terrain with the actual configured carvers and the optional
    /// structure adaptation density supplied by the structure-start stage.
    /// This does not place templates or create native entity receipts.
    pub fn generate_chunk_carved(&self,chunk_x:i32,chunk_z:i32,beardifier:Option<&crate::worldgen_p1::BeardifierDensity>)->Result<GeneratedOverworldChunk,WorldgenError>{
        self.generate_chunk_stages(chunk_x,chunk_z,beardifier,true)
    }
    /// Evaluate the structure-derived beardifier in the terrain and carver
    /// stages before a separately generated placement overlay. The supplied
    /// context contains actual pieces/junctions; no default synthetic start.
    pub fn generate_chunk_with_structures(&self,chunk_x:i32,chunk_z:i32,beardifier:&crate::worldgen_p1::BeardifierDensity)->Result<GeneratedOverworldChunk,WorldgenError>{
        self.generate_chunk_carved(chunk_x,chunk_z,Some(beardifier))
    }
    fn generate_chunk_stages(&self,chunk_x:i32,chunk_z:i32,beardifier:Option<&crate::worldgen_p1::BeardifierDensity>,carve:bool)->Result<GeneratedOverworldChunk,WorldgenError>{
        let [bx,bz]=aq_coords(chunk_x,chunk_z)?;
        let mut chunk=crate::anvil::DecodedChunk::empty(chunk_x,chunk_z);
        let mut d=self.graph.cursor_with_beardifier(beardifier);let mut climates=self.climate.cursor();let mut cache=BTreeMap::new();
        for (section,sec) in chunk.sections.iter_mut().enumerate(){
            let mut palette=Vec::<String>::new();let mut ids=BTreeMap::<String,u8>::new();let mut indices=[0u8;64];
            for x in 0..4usize{for y in 0..4usize{for z in 0..4usize{
                let p=[bx.div_euclid(4)+x as i32,section as i32*4-16+y as i32,bz.div_euclid(4)+z as i32];
                let name=self.quart_biome(&mut d,&mut climates,p)?;
                let id=if let Some(i)=ids.get(&name){*i}else{
                    let i=u8::try_from(palette.len()).map_err(|_|invalid("biome palette exceeds quart volume"))?;
                    palette.push(name.clone());ids.insert(name.clone(),i);i
                };
                cache.insert(p,name);
                indices[crate::types::section_biome_index(x,y,z)]=id;
            }}}
            sec.biomes=if palette.len()==1{crate::anvil::DecodedBiomeSection::Uniform(palette.remove(0))}
                else{crate::anvil::DecodedBiomeSection::Paletted{palette,indices}};
        }
        let mut aquifer=NoiseBasedAquifer::for_chunk(self.assets,self.seed,chunk_x,chunk_z,&mut d)?;
        let mut fluid_updates=BTreeSet::new();
        for x in 0..16usize{for z in 0..16usize{for y in -64..320{
            let gx=bx+x as i32;let gz=bz+z as i32;
            let value=d.router("final_density",gx,y,gz)?;
            let sample=aquifer.compute(&mut d,gx,y,gz,value)?;
            let state=sample.block_override.unwrap_or(self.stone);
            chunk.set_block(x,y,z,state);
            if sample.schedule_fluid_update&&crate::block_props::block_meta(state).has_fluid(){fluid_updates.insert([gx,y,gz]);}
        }}}
        self.apply_materials(&mut chunk,&mut d,&mut climates,&mut cache,&mut fluid_updates)?;
        if carve{
            let mask=crate::worldgen_p1::generate_overworld_carving_mask(self,chunk_x,chunk_z)?;
            self.apply_carving_mask(&mut chunk,&mask,&mut aquifer,CarvingCursors{density:&mut d,climate:&mut climates},&mut cache,&mut fluid_updates)?;
        }
        chunk.compact_sections();
        Ok(GeneratedOverworldChunk{chunk,fluid_updates})
    }
    /// MaterialSystem.topMaterial uses stoneDepthAbove=1, stoneDepthBelow=1
    /// and waterHeight=y+1 iff the just-carved state contains a fluid.
    /// It evaluates the same compiled rules and actual current heightmap.
    pub(crate) fn top_material(&self,chunk:&crate::anvil::DecodedChunk,d:&mut DensityCursor<'_>,climate:&mut BiomeClimateCursor<'_>,cache:&mut BTreeMap<[i32;3],String>,pos:[i32;3],has_fluid:bool)->AssetResult<Option<u32>>{
        let [gx,y,gz]=pos;let [bx,bz]=aq_coords(chunk.chunk_x,chunk.chunk_z)?;
        checked((bx..bx+16).contains(&gx)&&(bz..bz+16).contains(&gz)&&(-64..320).contains(&y),"top material outside chunk")?;
        let x=(gx-bx) as usize;let z=(gz-bz) as usize;
        let gradient_x=self.column_top(chunk,(x+1).min(15),z)-self.column_top(chunk,x.saturating_sub(1),z);
        let gradient_z=self.column_top(chunk,x,(z+1).min(15))-self.column_top(chunk,x,z.saturating_sub(1));
        let m=&self.materials;let fx=f64::from(gx);let fz=f64::from(gz);
        let surface_depth=(f64::from(m.noise("minecraft:surface",fx,0.0,fz)?)*2.75+3.0+m.random.at(gx,0,gz).next_double()*0.25) as i32;
        let secondary=f64::from(m.noise("minecraft:surface_secondary",fx,0.0,fz)?);
        let min_surface=d.router("chunk_surface_level",gx,0,gz)?.floor() as i32+surface_depth-8;
        let biome=self.block_biome(d,climate,cache,pos)?;
        let point=MaterialPoint{pos,above:1,below:1,water_height:if has_fluid{y+1}else{i32::MIN},surface_depth,secondary,min_surface,gradient_x,gradient_z,biome:&biome};
        m.eval(&m.root,&point,self.assets,d)
    }
    fn apply_carving_mask(&self,chunk:&mut crate::anvil::DecodedChunk,mask:&crate::worldgen_p1::P1CarvingMask,aquifer:&mut NoiseBasedAquifer,cursors:CarvingCursors<'_, '_, '_>,cache:&mut BTreeMap<[i32;3],String>,fluid_updates:&mut BTreeSet<[i32;3]>)->AssetResult<()>{
        let CarvingCursors{density:d,climate}=cursors;
        let [bx,bz]=aq_coords(chunk.chunk_x,chunk.chunk_z)?;
        let uncarvable=self.assets.block_tags.get("minecraft:uncarvable").ok_or_else(||invalid("missing UNCARVABLE tag"))?;
        // Actual 26.3 iterates marked contiguous vertical segments top-down;
        // grass/mycelium witness is local to each segment, not whole column.
        for segment in mask.segments(){
            let x=usize::from(segment.x);let z=usize::from(segment.z);
            let gx=bx+i32::from(segment.x);let gz=bz+i32::from(segment.z);
            let mut seen_surface=false;
            for y in (segment.min_y..=segment.max_y).rev(){
                let old=chunk.get_block(x,y,z);
                let block=self.assets.transforms.describe(old).ok_or_else(||invalid("unknown carved block state"))?;
                if uncarvable.contains(&block.name){continue;}
                if matches!(block.name.as_str(),"minecraft:grass_block"|"minecraft:mycelium"){seen_surface=true;}
                // New official carver does not synthesize cave_air or run a
                // separate old replaceables/water-neighbour precheck.
                let sample=aquifer.compute(d,gx,y,gz,0.0)?;
                let Some(state)=sample.block_override else{continue;};
                chunk.set_block(x,y,z,state);
                let has_fluid=crate::block_props::block_meta(state).has_fluid();
                if !has_fluid{fluid_updates.remove(&[gx,y,gz]);}
                else if sample.schedule_fluid_update{fluid_updates.insert([gx,y,gz]);}
                if seen_surface&&y>-64{
                    let below=chunk.get_block(x,y-1,z);
                    let name=self.assets.transforms.describe(below).ok_or_else(||invalid("unknown carve-floor state"))?;
                    if name.name=="minecraft:dirt" && let Some(floor)=self.top_material(chunk,d,climate,cache,[gx,y-1,gz],has_fluid)?{
                        chunk.set_block(x,y-1,z,floor);
                        if crate::block_props::block_meta(floor).has_fluid(){fluid_updates.insert([gx,y-1,gz]);}
                        else{fluid_updates.remove(&[gx,y-1,gz]);}
                    }
                }
            }
        }
        Ok(())
    }
    fn column_top(&self,chunk:&crate::anvil::DecodedChunk,x:usize,z:usize)->i32{
        for y in (-64..320).rev(){if !crate::block_props::block_meta(chunk.get_block(x,y,z)).is_air(){return y;}}
        -65
    }
    fn eroded_badlands(&self,chunk:&mut crate::anvil::DecodedChunk,x:usize,z:usize,gx:i32,gz:i32,top:i32)->AssetResult<()>{
        let m=&self.materials;let fx=f64::from(gx);let fz=f64::from(gz);
        let pillar=(f64::from(m.noise("minecraft:badlands_surface",fx,0.0,fz)?)*8.25).abs().min(f64::from(m.noise("minecraft:badlands_pillar",fx*0.2,0.0,fz*0.2)?*15.0));
        if pillar<=0.0{return Ok(());}
        let roof=(f64::from(m.noise("minecraft:badlands_pillar_roof",fx*0.75,0.0,fz*0.75)?)*1.5).abs();
        let target=(64.0+(pillar*pillar*2.5).min((roof*50.0).ceil()+24.0)).floor() as i32;
        if top>target{return Ok(());}
        for y in (-64..=target).rev(){
            let b=chunk.get_block(x,y,z);if b==self.stone{break;}
            if b==self.water{return Ok(());}
        }
        for y in (-64..=target).rev(){
            if !crate::block_props::block_meta(chunk.get_block(x,y,z)).is_air(){break;}
            chunk.set_block(x,y,z,self.stone);
        }
        Ok(())
    }
    fn frozen_ocean(&self,chunk:&mut crate::anvil::DecodedChunk,column:FrozenOceanColumn,top:i32,min_surface:i32,biome:&str)->AssetResult<()>{
        let FrozenOceanColumn{x,z,gx,gz}=column;
        let m=&self.materials;let fx=f64::from(gx);let fz=f64::from(gz);
        let pillar=(f64::from(m.noise("minecraft:iceberg_surface",fx,0.0,fz)?)*8.25).abs().min(f64::from(m.noise("minecraft:iceberg_pillar",fx*1.28,0.0,fz*1.28)?*15.0));
        if pillar<=1.8{return Ok(());}
        let roof=(f64::from(m.noise("minecraft:iceberg_pillar_roof",fx*1.17,0.0,fz*1.17)?)*1.5).abs();
        let mut height=(pillar*pillar*1.2).min((roof*40.0).ceil()+14.0);
        let biome=self.assets.biomes.get(biome).ok_or_else(||invalid("iceberg biome missing"))?;
        if m.temperature.temperature(biome,gx,m.sea,gz,m.sea)?>0.1{height-=2.0;}
        if height<=2.0{return Ok(());}
        let below=f64::from(m.sea)-height-7.0;let above=height+f64::from(m.sea);
        let mut rng=m.random.at(gx,0,gz);let snow_limit=2+rng.bounded_nonzero(4);let snow_y=m.sea+18+rng.bounded_nonzero(10) as i32;
        let mut snow_count=0;
        for y in (min_surface..=top.max(above as i32+1)).rev(){
            let b=chunk.get_block(x,y,z);
            let air_ok=crate::block_props::block_meta(b).is_air()&&y<(above as i32)&&rng.next_double()>0.01;
            let water_ok=!air_ok&&b==self.water&&y>below as i32&&y<m.sea&&rng.next_double()>0.15;
            if air_ok||water_ok{
                let state=if snow_count<=snow_limit&&y>snow_y{snow_count+=1;m.snow}else{m.ice};
                chunk.set_block(x,y,z,state);
            }
        }
        Ok(())
    }
    fn apply_materials(&self,chunk:&mut crate::anvil::DecodedChunk,d:&mut DensityCursor<'_>,climate:&mut BiomeClimateCursor<'_>,cache:&mut BTreeMap<[i32;3],String>,fluid_updates:&mut BTreeSet<[i32;3]>)->AssetResult<()>{
        let [bx,bz]=aq_coords(chunk.chunk_x,chunk.chunk_z)?;let m=&self.materials;
        for x in 0..16usize{for z in 0..16usize{
            let gx=bx+x as i32;let gz=bz+z as i32;
            let original_top=self.column_top(chunk,x,z)+1;
            let biome_at_top=self.block_biome(d,climate,cache,[gx,original_top,gz])?;
            if biome_at_top=="minecraft:eroded_badlands"{self.eroded_badlands(chunk,x,z,gx,gz,original_top)?;}
            let top=self.column_top(chunk,x,z)+1;
            let gradient_x=self.column_top(chunk,(x+1).min(15),z)-self.column_top(chunk,x.saturating_sub(1),z);
            let gradient_z=self.column_top(chunk,x,(z+1).min(15))-self.column_top(chunk,x,z.saturating_sub(1));
            let f64x=f64::from(gx);let f64z=f64::from(gz);
            let surface_depth=(f64::from(m.noise("minecraft:surface",f64x,0.0,f64z)?)*2.75+3.0+m.random.at(gx,0,gz).next_double()*0.25) as i32;
            let secondary=f64::from(m.noise("minecraft:surface_secondary",f64x,0.0,f64z)?);
            let min_surface=d.router("chunk_surface_level",gx,0,gz)?.floor() as i32+surface_depth-8;
            let mut depth_above=0i32;let mut water_height=i32::MIN;let mut stone_bottom=i32::MAX;
            for y in (-64..=top).rev(){
                let state=chunk.get_block(x,y,z);let block=crate::block_props::block_meta(state);
                if block.is_air(){depth_above=0;water_height=i32::MIN;continue;}
                if block.has_fluid(){if water_height==i32::MIN{water_height=y+1;}continue;}
                if stone_bottom>=y{
                    stone_bottom=AQUIFER_DRY_LEVEL;
                    for q in (-65..y).rev(){
                        let b=crate::block_props::block_meta(chunk.get_block(x,q,z));
                        if b.is_air()||b.has_fluid(){stone_bottom=q+1;break;}
                    }
                }
                depth_above+=1;
                let biome=self.block_biome(d,climate,cache,[gx,y,gz])?;
                let point=MaterialPoint{pos:[gx,y,gz],above:depth_above,below:y-stone_bottom+1,water_height,surface_depth,secondary,min_surface,gradient_x,gradient_z,biome:&biome};
                if let Some(state)=m.eval(&m.root,&point,self.assets,d)?{
                    chunk.set_block(x,y,z,state);
                    if crate::block_props::block_meta(state).has_fluid(){fluid_updates.insert([gx,y,gz]);}
                }
            }
            if biome_at_top=="minecraft:frozen_ocean"||biome_at_top=="minecraft:deep_frozen_ocean"{self.frozen_ocean(chunk,FrozenOceanColumn{x,z,gx,gz},original_top,min_surface,&biome_at_top)?;}
        }}
        fluid_updates.retain(|p|{
            if p[0]<bx||p[0]>=bx+16||p[2]<bz||p[2]>=bz+16{return false;}
            crate::block_props::block_meta(chunk.get_block((p[0]-bx) as usize,p[1],(p[2]-bz) as usize)).has_fluid()
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn resolve_generated_dir() -> Option<PathBuf> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()?
            .parent()?
            .to_path_buf();
        let direct = root.join("generated");
        if direct.join("server.jar").is_file() && direct.join("reports/blocks.json").is_file() {
            return Some(direct);
        }
        let dot_git = root.join(".git");
        if dot_git.is_file() {
            if let Ok(text) = std::fs::read_to_string(&dot_git) {
                if let Some(raw) = text.trim().strip_prefix("gitdir:") {
                    let raw_path = PathBuf::from(raw.trim());
                    let gitdir = if raw_path.is_absolute() { raw_path } else { root.join(raw_path) };
                    if let Some(main_root) = gitdir.parent().and_then(Path::parent).and_then(Path::parent) {
                        let cand = main_root.join("generated");
                        if cand.join("server.jar").is_file() && cand.join("reports/blocks.json").is_file() {
                            return Some(cand);
                        }
                    }
                }
            }
        }
        None
    }

    #[test]
    fn official_mc263_worldgen_assets_load_all_1511_nbt_1144_json_7594_biomes_44_densities() {
        let Some(gen_dir) = resolve_generated_dir() else {
            eprintln!("official generated/ assets absent; skipping live JAR test");
            return;
        };
        let jar = gen_dir.join("server.jar");
        let reports = gen_dir.join("reports");
        let assets = WorldgenAssets::load(&jar, &reports).expect("official MC 26.3 worldgen assets must load cleanly");
        assert_eq!(assets.counts.structures, 1511);
        assert_eq!(assets.counts.placed_blocks, 1_170_664);
        assert_eq!(assets.counts.multi_palette_templates, 20);
        assert_eq!(assets.counts.templates_with_entities, 172);
        assert_eq!(assets.counts.entities, 288);
        assert_eq!(assets.counts.block_entities, 5597);
        assert_eq!(assets.counts.worldgen_json, 1144);
        assert_eq!(assets.counts.biome_parameters, 7594);
        assert_eq!(assets.counts.block_states, 35_723);
        assert_eq!(assets.density_types_registered.len(), 44);
        assert_eq!(assets.biomes.len(), 67);
        assert_eq!(assets.structures.len(), 52);
        assert_eq!(assets.structure_sets.len(), 21);
        assert_eq!(assets.noise_settings.len(), 7);
        assert_eq!(assets.densities.len(), 55);
        assert_eq!(assets.pools.len(), 245);
        assert_eq!(assets.processors.len(), 40);
        assert_eq!(
            assets.unresolved_pool_templates,
            BTreeSet::from([(
                "minecraft:ancient_city/walls/no_corners".to_owned(),
                "minecraft:ancient_city/walls/intact_horizontal_wall_stairs_5".to_owned(),
            )])
        );
        // Fail-closed negative check: missing JAR path must return Err.
        assert!(WorldgenAssets::load(&gen_dir.join("missing.jar"), &reports).is_err());
    }

    const MC263_NOISE_ORACLE_TSV: &str = include_str!("../tests/fixtures/mc263_noise_oracle.tsv");

    #[test]
    fn wg2a_xoroshiro_rng_and_positional_hash_match_mc263_java_oracle_bit_exact() {
        let mut rng_checked = 0usize;
        let mut pos_checked = 0usize;
        let mut cur_seed: Option<i64> = None;
        let mut cur_rng: Option<WorldgenRandom> = None;
        let mut cur_step: usize = 0;

        for line in MC263_NOISE_ORACLE_TSV.lines().filter(|l| !l.trim().is_empty()) {
            let cols: Vec<&str> = line.split('\t').collect();
            match cols[0] {
                "rng" => {
                    assert_eq!(cols.len(), 4);
                    let seed: i64 = cols[1].parse().unwrap();
                    let step: usize = cols[2].parse().unwrap();
                    let expected = u64::from_str_radix(cols[3], 16).unwrap();
                    if cur_seed != Some(seed) || step == 0 {
                        cur_seed = Some(seed);
                        cur_rng = Some(WorldgenRandom::from_seed(seed));
                        cur_step = 0;
                    }
                    assert_eq!(step, cur_step, "non-sequential rng oracle step");
                    let actual = cur_rng.as_mut().unwrap().next_long();
                    assert_eq!(actual, expected, "rng mismatch seed={seed} step={step}");
                    cur_step += 1;
                    rng_checked += 1;
                }
                "pos" => {
                    assert_eq!(cols.len(), 6);
                    let seed: i64 = cols[1].parse().unwrap();
                    let x: i32 = cols[2].parse().unwrap();
                    let y: i32 = cols[3].parse().unwrap();
                    let z: i32 = cols[4].parse().unwrap();
                    let expected = u64::from_str_radix(cols[5], 16).unwrap();
                    let actual = WorldgenRandomFactory::from_world_seed(seed).at(x, y, z).next_long();
                    assert_eq!(actual, expected, "pos mismatch seed={seed} xyz=({x},{y},{z})");
                    pos_checked += 1;
                }
                _ => {}
            }
        }
        assert_eq!(rng_checked, 24);
        assert_eq!(pos_checked, 21);
    }

    #[test]
    fn wg2a_all_1452_noise_and_blended_records_and_7594_climate_tree_match_mc263_oracle() {
        let Some(gen_dir) = resolve_generated_dir() else {
            eprintln!("official generated/ assets absent; skipping full JAR noise+climate oracle test");
            return;
        };
        let assets = WorldgenAssets::load(&gen_dir.join("server.jar"), &gen_dir.join("reports"))
            .expect("official MC 26.3 worldgen assets must load");

        let mut total_records = 0usize;
        let mut rng_count = 0usize;
        let mut pos_count = 0usize;
        let mut normal_count = 0usize;
        let mut blended_count = 0usize;
        let mut normal_cache: BTreeMap<(i64, String), NamedWorldgenNoise> = BTreeMap::new();
        let mut blended_cache: BTreeMap<(i64, String), BlendedTerrainNoise> = BTreeMap::new();
        let mut rng_streams: BTreeMap<i64, WorldgenRandom> = BTreeMap::new();

        let df_registry = assets
            .registries
            .get("density_function")
            .expect("density_function registry must exist");

        for line in MC263_NOISE_ORACLE_TSV.lines().filter(|l| !l.trim().is_empty()) {
            let cols: Vec<&str> = line.split('\t').collect();
            total_records += 1;
            match cols[0] {
                "rng" => {
                    let seed: i64 = cols[1].parse().unwrap();
                    let expected = u64::from_str_radix(cols[3], 16).unwrap();
                    let rng = rng_streams
                        .entry(seed)
                        .or_insert_with(|| WorldgenRandom::from_seed(seed));
                    assert_eq!(rng.next_long(), expected, "rng mismatch on line: {line}");
                    rng_count += 1;
                }
                "pos" => {
                    let seed: i64 = cols[1].parse().unwrap();
                    let x: i32 = cols[2].parse().unwrap();
                    let y: i32 = cols[3].parse().unwrap();
                    let z: i32 = cols[4].parse().unwrap();
                    let expected = u64::from_str_radix(cols[5], 16).unwrap();
                    let actual = WorldgenRandomFactory::from_world_seed(seed).at(x, y, z).next_long();
                    assert_eq!(actual, expected, "pos mismatch on line: {line}");
                    pos_count += 1;
                }
                "normal" => {
                    assert_eq!(cols.len(), 7);
                    let seed: i64 = cols[1].parse().unwrap();
                    let id = cols[2];
                    let x: i32 = cols[3].parse().unwrap();
                    let y: i32 = cols[4].parse().unwrap();
                    let z: i32 = cols[5].parse().unwrap();
                    let expected_bits = u32::from_str_radix(cols[6], 16).unwrap();
                    let key = (seed, id.to_owned());
                    let sampler = normal_cache.entry(key).or_insert_with(|| {
                        let factory = WorldgenRandomFactory::from_world_seed(seed);
                        NamedWorldgenNoise::from_assets(&assets, &factory, id)
                            .expect("official noise definition must construct")
                    });
                    let actual_bits = sampler.sample(f64::from(x), f64::from(y), f64::from(z)).to_bits();
                    assert_eq!(
                        actual_bits, expected_bits,
                        "NormalNoise bit mismatch seed={seed} id={id} xyz=({x},{y},{z}): got {actual_bits:08x}, expected {expected_bits:08x}"
                    );
                    normal_count += 1;
                }
                "blended" => {
                    assert_eq!(cols.len(), 7);
                    let seed: i64 = cols[1].parse().unwrap();
                    let id = cols[2];
                    let x: i32 = cols[3].parse().unwrap();
                    let y: i32 = cols[4].parse().unwrap();
                    let z: i32 = cols[5].parse().unwrap();
                    let expected_bits = u32::from_str_radix(cols[6], 16).unwrap();
                    let key = (seed, id.to_owned());
                    let sampler = blended_cache.entry(key).or_insert_with(|| {
                        let raw = df_registry
                            .get(id)
                            .and_then(Value::as_object)
                            .expect("old_blended_noise density function object must exist");
                        let factory = WorldgenRandomFactory::from_world_seed(seed);
                        BlendedTerrainNoise::from_world_seed(
                            &factory,
                            raw["xz_scale"].as_f64().unwrap(),
                            raw["y_scale"].as_f64().unwrap(),
                            raw["xz_factor"].as_f64().unwrap(),
                            raw["y_factor"].as_f64().unwrap(),
                            raw["smear_scale_multiplier"].as_f64().unwrap(),
                        )
                        .expect("BlendedTerrainNoise must construct from official JSON")
                    });
                    let actual_bits = sampler.sample(x, y, z).to_bits();
                    assert_eq!(
                        actual_bits, expected_bits,
                        "BlendedTerrainNoise bit mismatch seed={seed} id={id} xyz=({x},{y},{z}): got {actual_bits:08x}, expected {expected_bits:08x}"
                    );
                    blended_count += 1;
                }
                other => panic!("unexpected oracle record kind: {other}"),
            }
        }
        assert_eq!(total_records, 1452);
        assert_eq!(rng_count, 24);
        assert_eq!(pos_count, 21);
        assert_eq!(normal_count, 1344);
        assert_eq!(blended_count, 63);

        // Unknown noise ID must fail closed.
        let f0 = WorldgenRandomFactory::from_world_seed(0);
        assert!(NamedWorldgenNoise::from_assets(&assets, &f0, "minecraft:nonexistent_noise").is_err());

        // Verify BiomeClimateTree over all 7,594 official Overworld rows against brute-force squared distance.
        let tree = BiomeClimateTree::from_assets(&assets).expect("7594 BiomeClimateTree must build");
        assert_eq!(tree.entry_count(), 7594);

        let brute_min_dist = |coords: [f32; 6]| -> (i64, Vec<&str>) {
            let target = [
                quantize_climate_coordinate(coords[0]),
                quantize_climate_coordinate(coords[1]),
                quantize_climate_coordinate(coords[2]),
                quantize_climate_coordinate(coords[3]),
                quantize_climate_coordinate(coords[4]),
                quantize_climate_coordinate(coords[5]),
                0i64,
            ];
            let mut min_d = i64::MAX;
            let mut winners = Vec::new();
            for row in &assets.biome_parameters {
                let bounds = [
                    (quantize_climate_coordinate(row.temperature.min as f32), quantize_climate_coordinate(row.temperature.max as f32)),
                    (quantize_climate_coordinate(row.humidity.min as f32), quantize_climate_coordinate(row.humidity.max as f32)),
                    (quantize_climate_coordinate(row.continentalness.min as f32), quantize_climate_coordinate(row.continentalness.max as f32)),
                    (quantize_climate_coordinate(row.erosion.min as f32), quantize_climate_coordinate(row.erosion.max as f32)),
                    (quantize_climate_coordinate(row.depth.min as f32), quantize_climate_coordinate(row.depth.max as f32)),
                    (quantize_climate_coordinate(row.weirdness.min as f32), quantize_climate_coordinate(row.weirdness.max as f32)),
                    (quantize_climate_coordinate(row.offset as f32), quantize_climate_coordinate(row.offset as f32)),
                ];
                let mut dist = 0i64;
                for ((lo, hi), p) in bounds.into_iter().zip(target) {
                    let d = (p - hi).max(lo - p).max(0);
                    dist += d * d;
                }
                if dist < min_d {
                    min_d = dist;
                    winners.clear();
                    winners.push(row.biome.as_str());
                } else if dist == min_d {
                    winners.push(row.biome.as_str());
                }
            }
            (min_d, winners)
        };

        let mut cursor = tree.cursor();
        let mut checked_queries = 0usize;
        for t in [-1.1_f32, -0.5, 0.0, 0.45, 1.05] {
            for h in [-0.9_f32, 0.0, 0.85] {
                for c in [-1.05_f32, -0.2, 0.15, 0.7] {
                    for e in [-0.8_f32, 0.1, 0.75] {
                        for d in [0.0_f32, 0.5, 1.1] {
                            let coords = [t, h, c, e, d, (t * 0.37 - h * 0.29).clamp(-1.0, 1.0)];
                            let got = cursor.find(coords).expect("finite climate query must succeed");
                            let (_min_d, winners) = brute_min_dist(coords);
                            assert!(
                                winners.contains(&got),
                                "BiomeClimateTree suboptimal biome {got} for {coords:?}; optimal set={winners:?}"
                            );
                            checked_queries += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(checked_queries, 540);

        // Negative guards on climate cursor: NaN and +/-Infinity must fail closed.
        assert!(cursor.find([f32::NAN, 0.0, 0.0, 0.0, 0.0, 0.0]).is_err());
        assert!(cursor.find([0.0, f32::INFINITY, 0.0, 0.0, 0.0, 0.0]).is_err());
        assert!(cursor.find([0.0, 0.0, f32::NEG_INFINITY, 0.0, 0.0, 0.0]).is_err());
    }

    #[test]
    fn wg2a_negative_guards_fail_closed() {
        let mut rng = WorldgenRandom::from_seed(42);
        assert!(rng.next_bounded(0).is_err());
        assert!(rng.next_bounded((i32::MAX as u32) + 1).is_err());
        assert!(rng.next_bounded(1).unwrap() == 0);
        assert!(rng.next_bounded(100).unwrap() < 100);

        let factory = WorldgenRandomFactory::from_world_seed(42);
        assert!(BlendedTerrainNoise::from_world_seed(&factory, 0.0, 1.0, 80.0, 160.0, 8.0).is_err());
        assert!(BlendedTerrainNoise::from_world_seed(&factory, 1001.0, 1.0, 80.0, 160.0, 8.0).is_err());
        assert!(BlendedTerrainNoise::from_world_seed(&factory, f64::NAN, 1.0, 80.0, 160.0, 8.0).is_err());
        assert!(BlendedTerrainNoise::from_world_seed(&factory, 0.25, 0.125, 80.0, 160.0, 0.5).is_err());
        assert!(BlendedTerrainNoise::from_world_seed(&factory, 0.25, 0.125, 80.0, 160.0, 9.0).is_err());

        let bad_params = NoiseParameters {
            base_octave: 0,
            base_amplitude: -1.0,
            octave_count: Some(1),
            amplitude_modifiers: None,
        };
        assert!(NamedWorldgenNoise::from_parameters(&factory, "minecraft:bad", &bad_params).is_err());
        let bad_octaves = NoiseParameters {
            base_octave: 0,
            base_amplitude: 1.0,
            octave_count: Some(0),
            amplitude_modifiers: None,
        };
        assert!(NamedWorldgenNoise::from_parameters(&factory, "minecraft:bad", &bad_octaves).is_err());
    }

    #[test]
    fn wg2b_overworld_seed_12345_matches_mc263_golden_biomes_sha256_bedrock_and_plains_locate() {
        let Some(gen_dir) = resolve_generated_dir() else {
            eprintln!("official generated/ assets absent; skipping WG-2B golden oracle test");
            return;
        };
        let assets = WorldgenAssets::load(&gen_dir.join("server.jar"), &gen_dir.join("reports"))
            .expect("official MC 26.3 worldgen assets must load");
        let golden: Value = serde_json::from_str(include_str!(
            "../../../verify/mc263-oracle/golden/server_oracle_golden.json"
        ))
        .expect("server_oracle_golden.json must parse");
        let golden_chunks = golden["chunks_r_0_0_mca"]
            .as_object()
            .expect("chunks_r_0_0_mca object");

        let generator = OverworldGenerator::new(&assets, 12345).expect("OverworldGenerator(12345)");
        assert_eq!(
            generator.sample_biome(-72, 16, 80).expect("plains locate quart"),
            "minecraft:plains"
        );

        let bedrock_id = arrow_protocol::generated::blocks::BEDROCK as u32;
        let water_id = arrow_protocol::generated::blocks::WATER as u32;
        for (cx, cz, key, expected_total_bedrock) in [
            (0, 0, "0,0", 778usize),
            (1, 0, "1,0", 794usize),
            (0, 1, "0,1", 760usize),
        ] {
            let chunk = generator.generate_chunk(cx, cz).expect("generate_chunk");
            let g = &golden_chunks[key];

            // 1. Canonical 3D biomes SHA-256 across all 24 sections x 4x4x4 = 1,536 quarts.
            let mut hasher = Sha256::new();
            for sec in &chunk.sections {
                for by in 0..4 {
                    for bz in 0..4 {
                        for bx in 0..4 {
                            hasher.update(sec.biomes.get_biome(bx, by, bz).as_bytes());
                            hasher.update(b"\n");
                        }
                    }
                }
            }
            let actual_biomes_sha = format!("{:x}", hasher.finalize());
            let expected_biomes_sha = g["canonical_biomes_sha256"].as_str().unwrap();
            assert_eq!(
                actual_biomes_sha, expected_biomes_sha,
                "chunk ({cx},{cz}) canonical_biomes_sha256 mismatch"
            );

            // 2. Exact bedrock_by_y distribution for y = -64..-60 (section 0, local y 0..5).
            let mut total_bedrock = 0usize;
            for ly in 0..5usize {
                let wy = -64 + ly as i32;
                let mut count = 0usize;
                for lz in 0..16usize {
                    for lx in 0..16usize {
                        if chunk.sections[0].get_block_by_index((ly << 8) | (lz << 4) | lx) == bedrock_id {
                            count += 1;
                        }
                    }
                }
                let expected = g["bedrock_by_y"][wy.to_string()].as_u64().unwrap() as usize;
                assert_eq!(count, expected, "chunk ({cx},{cz}) y={wy} bedrock count mismatch");
                total_bedrock += count;
            }
            assert_eq!(total_bedrock, expected_total_bedrock);

            // 3. Ocean surface at (0, 62, 0) in chunk (0, 0) is minecraft:water (sec 7, ly 14).
            if cx == 0 && cz == 0 {
                let state_y62 = chunk.sections[7].get_block_by_index(14 << 8);
                assert_eq!(state_y62, water_id, "chunk (0,0) column (0,0) y=62 must be water");
            }
        }
    }
}
