#![forbid(unsafe_code)]
//! Local MC 26.3 feature-decoration primitives on real decoded chunk postimages.
//! This module does not construct missing terrain, publish chunks, or manufacture
//! an upstream feature index. Its caller supplies the generated chunk region and
//! the generator's ordered feature invocations. Deferred vanilla branches
//! are reported as errors rather than replaced by synthetic geometry.

use crate::anvil::DecodedChunk;
use crate::block_props::ExactBlockState;
use crate::types::{MIN_Y,MAX_Y_EXCLUSIVE,MIN_SECTION_Y};
use crate::heightmap::HeightmapKind;
use crate::worldgen::{WorldgenAssets,WorldgenRandom};
use flate2::{Crc,read::DeflateDecoder};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest,Sha256};
use std::collections::{BTreeMap,BTreeSet,VecDeque};
use std::fs::File;
use std::io::Read;
use std::path::Path;

const OUTER_SHA:&str="d052f14d7a173734fba553711e5b570162e2f2a313267ee31a21b975a679be64";
const INNER_SHA:&str="a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6";
const BLOCKS_SHA:&str="7a0de8aaf7b04d00c40b8ffdc4cfe75184cff2e821d336a020573201867105a4";
const REGISTRIES_SHA:&str="51f62d56f8bd0e9134ee88dd9226b64e9e56cf6a32377540d44291bf47ecdac6";
const BIOME_PARAMS_SHA:&str="ca63573e405dba0ef1010d6b324feeaa7d6b5c4dc895ffb6daf0988f1e44ef79";
const MIB:usize=1024*1024;
const MAX_ATTEMPT_WRITES:usize=65_536;
const MAX_RECURSION:usize=32;

#[derive(Debug,thiserror::Error)]
pub enum FeatureError{
    #[error("feature IO: {0}")]Io(#[from]std::io::Error),
    #[error("feature JSON: {0}")]Json(#[from]serde_json::Error),
    #[error("invalid official feature data: {0}")]Invalid(String),
    #[error("deferred MC 26.3 feature rule: {0}")]DeferredFeatureRule(String),
    #[error("missing generated chunk at {0:?}")]MissingChunk((i32,i32)),
    #[error("feature coordinate outside generated height: {0:?}")]Outside(Pos),
    #[error("block entity disposition required at {0:?}")]BlockEntity(Pos),
    #[error("feature attempt exceeded bounded work: {0}")]Capacity(&'static str),
}
pub type FeatureResult<T>=Result<T,FeatureError>;
fn invalid(s:impl Into<String>)->FeatureError{FeatureError::Invalid(s.into())}
fn missing(s:impl Into<String>)->FeatureError{FeatureError::DeferredFeatureRule(s.into())}
fn read_pinned(path:&Path,limit:usize,sha:&str)->FeatureResult<Vec<u8>>{
    let f=File::open(path)?;
    if f.metadata()?.len()>limit as u64{return Err(invalid("official file bound"));}
    let mut b=Vec::new();f.take(limit as u64+1).read_to_end(&mut b)?;
    if b.len()>limit||format!("{:x}",Sha256::digest(&b))!=sha{return Err(invalid(format!("official pin mismatch {}",path.display())));}
    Ok(b)
}
fn bytes(b:&[u8],i:usize,n:usize)->FeatureResult<&[u8]>{
    i.checked_add(n).and_then(|e|b.get(i..e)).ok_or_else(||invalid("ZIP bounds"))
}
fn le16(b:&[u8],i:usize)->FeatureResult<u16>{Ok(u16::from_le_bytes(bytes(b,i,2)?.try_into().map_err(|_|invalid("ZIP u16"))?))}
fn le32(b:&[u8],i:usize)->FeatureResult<u32>{Ok(u32::from_le_bytes(bytes(b,i,4)?.try_into().map_err(|_|invalid("ZIP u32"))?))}
#[derive(Clone,Debug)]
struct ZipRow{local:usize,compressed:usize,expanded:usize,crc:u32,method:u16,flags:u16}
// WorldgenAssets currently does not retain block tags. Read only the needed
// extra assets directly from the same SHA-pinned nested archive. No extraction.
struct PinnedZip<'a>{bytes:&'a[u8],directory:usize,entries:BTreeMap<String,ZipRow>}
impl<'a>PinnedZip<'a>{
    fn open(b:&'a[u8])->FeatureResult<Self>{
        if b.len()<22{return Err(invalid("ZIP short"));}
        let start=b.len().saturating_sub(22+65535);
        let end=(start..=b.len()-22).rev().find(|&i|b.get(i..i+4)==Some(b"PK\x05\x06")&&le16(b,i+20).is_ok_and(|n|i+22+usize::from(n)==b.len())).ok_or_else(||invalid("ZIP EOCD"))?;
        let count=usize::from(le16(b,end+10)?);
        if le16(b,end+4)?!=0||le16(b,end+6)?!=0||usize::from(le16(b,end+8)?)!=count||count>=65535{return Err(invalid("ZIP multi-disk or ZIP64"));}
        let directory=le32(b,end+16)? as usize;
        if directory.checked_add(le32(b,end+12)? as usize)!=Some(end){return Err(invalid("ZIP directory bound"));}
        let mut at=directory;let mut entries=BTreeMap::new();
        for _ in 0..count{
            if bytes(b,at,4)?!=b"PK\x01\x02"{return Err(invalid("ZIP central signature"));}
            let flags=le16(b,at+8)?;let method=le16(b,at+10)?;
            if flags&!0x0808!=0||!matches!(method,0|8)||le16(b,at+34)?!=0{return Err(invalid("ZIP unsupported flags/method"));}
            let n=usize::from(le16(b,at+28)?);let extra=usize::from(le16(b,at+30)?);let comment=usize::from(le16(b,at+32)?);
            let name=std::str::from_utf8(bytes(b,at+46,n)?).map_err(|_|invalid("ZIP name utf8"))?;
            if name.is_empty()||name.starts_with('/')||name.contains('\\')||name.split('/').any(|v|v==".."||v=="."){return Err(invalid("ZIP unsafe member"));}
            let row=ZipRow{local:le32(b,at+42)? as usize,compressed:le32(b,at+20)? as usize,expanded:le32(b,at+24)? as usize,crc:le32(b,at+16)?,method,flags};
            if row.local>=directory||row.compressed>b.len(){return Err(invalid("ZIP local row bounds"));}
            if entries.insert(name.to_owned(),row).is_some(){return Err(invalid("ZIP duplicate member"));}
            at=at.checked_add(46+n+extra+comment).ok_or_else(||invalid("ZIP directory overflow"))?;
            if at>end{return Err(invalid("ZIP directory overrun"));}
        }
        if at!=end{return Err(invalid("ZIP directory trailing data"));}
        Ok(Self{bytes:b,directory,entries})
    }
    fn member(&self,name:&str,limit:usize)->FeatureResult<Vec<u8>>{
        let r=self.entries.get(name).ok_or_else(||invalid(format!("ZIP missing {name}")))?;
        if r.expanded>limit{return Err(invalid("ZIP expanded limit"));}
        let b=self.bytes;let at=r.local;
        if bytes(b,at,4)?!=b"PK\x03\x04"||le16(b,at+6)?!=r.flags||le16(b,at+8)?!=r.method{return Err(invalid("ZIP local signature/flags"));}
        let n=usize::from(le16(b,at+26)?);let extra=usize::from(le16(b,at+28)?);
        if bytes(b,at+30,n)?!=name.as_bytes(){return Err(invalid("ZIP local name"));}
        if r.flags&8==0&&(le32(b,at+14)?!=r.crc||le32(b,at+18)? as usize!=r.compressed||le32(b,at+22)? as usize!=r.expanded){return Err(invalid("ZIP local size/CRC"));}
        let start=at.checked_add(30+n+extra).ok_or_else(||invalid("ZIP member offset"))?;
        if start.checked_add(r.compressed).is_none_or(|e|e>self.directory){return Err(invalid("ZIP member overlaps directory"));}
        let end=start+r.compressed;
        if r.flags&8!=0{let d=if bytes(b,end,4)?==b"PK\x07\x08"{end+4}else{end};
            if d.checked_add(12).is_none_or(|n|n>self.directory)||le32(b,d)?!=r.crc||le32(b,d+4)? as usize!=r.compressed||le32(b,d+8)? as usize!=r.expanded{return Err(invalid("ZIP descriptor mismatch"));}}
        let compressed=bytes(b,start,r.compressed)?;
        let out=if r.method==0{
            if r.compressed!=r.expanded{return Err(invalid("ZIP stored size"));}
            compressed.to_vec()
        }else{
            let mut reader=DeflateDecoder::new(compressed);let mut out=Vec::with_capacity(r.expanded);
            (&mut reader).take(r.expanded as u64+1).read_to_end(&mut out)?;
            if reader.total_in()!=r.compressed as u64{return Err(invalid("ZIP trailing deflate bytes"));}
            out
        };
        let mut crc=Crc::new();crc.update(&out);
        if out.len()!=r.expanded||crc.sum()!=r.crc{return Err(invalid("ZIP member size/CRC mismatch"));}
        Ok(out)
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BlockTagFile{values:Vec<String>}
#[derive(Deserialize)]
struct ReportBlock{states:Vec<ReportState>}
#[derive(Deserialize)]
struct ReportState{id:u32,#[serde(default)]default:bool,#[serde(default)]properties:BTreeMap<String,String>}
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct FeatureAssetCounts{
    pub configured:usize,pub placed:usize,pub block_tags:usize,pub feature_types:usize,pub trunk_types:usize,
    pub foliage_types:usize,pub provider_types:usize,pub decorator_types:usize,pub modifier_types:usize,
}
pub struct OfficialFeatureData<'a>{
    assets:&'a WorldgenAssets,defaults:BTreeMap<String,u32>,tags:BTreeMap<String,BTreeSet<String>>,
    types:BTreeMap<String,BTreeSet<String>>,tag_order:BTreeMap<String,Vec<String>>,
    domains:BTreeMap<String,BTreeMap<String,BTreeSet<String>>>,overworld_biomes:Vec<String>,
    feature_noise:parking_lot::Mutex<BTreeMap<(i64,String),LegacyFeatureNoise>>,biome_info:LegacyGradient,
    pub counts:FeatureAssetCounts,
}
fn obj(v:&Value)->FeatureResult<&serde_json::Map<String,Value>>{v.as_object().ok_or_else(||invalid("expected object"))}
fn get<'a>(v:&'a Value,k:&str)->FeatureResult<&'a Value>{v.get(k).ok_or_else(||invalid(format!("missing {k}")))}
fn string(v:&Value)->FeatureResult<&str>{v.as_str().ok_or_else(||invalid("expected string"))}
fn array(v:&Value)->FeatureResult<&[Value]>{v.as_array().map(Vec::as_slice).ok_or_else(||invalid("expected array"))}
fn int(v:&Value)->FeatureResult<i32>{v.as_i64().and_then(|n|i32::try_from(n).ok()).ok_or_else(||invalid("expected i32"))}
fn bool_field(v:&Value,k:&str,default:bool)->FeatureResult<bool>{
    v.get(k).map_or(Ok(default),|v|v.as_bool().ok_or_else(||invalid(format!("invalid boolean {k}"))))
}
fn int_field(v:&Value,k:&str,default:i32)->FeatureResult<i32>{v.get(k).map_or(Ok(default),int)}
fn probability(v:&Value)->FeatureResult<f32>{
    v.as_f64().filter(|n|n.is_finite()&&(0.0..=1.0).contains(n)).map(|n|n as f32).ok_or_else(||invalid("invalid probability"))
}
impl<'a> OfficialFeatureData<'a>{
    pub fn load(assets:&'a WorldgenAssets,server_jar:&Path,reports_dir:&Path)->FeatureResult<Self>{
        let outer=read_pinned(server_jar,128*MIB,OUTER_SHA)?;
        let inner=PinnedZip::open(&outer)?.member("META-INF/versions/26.3/server-26.3.jar",64*MIB)?;
        if format!("{:x}",Sha256::digest(&inner))!=INNER_SHA{return Err(invalid("inner JAR pin"));}
        let archive=PinnedZip::open(&inner)?;
        let report=read_pinned(&reports_dir.join("blocks.json"),16*MIB,BLOCKS_SHA)?;
        let values:BTreeMap<String,ReportBlock>=serde_json::from_slice(&report)?;
        let mut defaults=BTreeMap::new();let mut domains=BTreeMap::new();let mut total=0usize;
        for (name,row) in values{
            let mut default=None;let mut domain=BTreeMap::<String,BTreeSet<String>>::new();
            for s in row.states{
                let state=assets.transforms.describe(s.id).ok_or_else(||invalid("state absent from WorldgenAssets"))?;
                if state.name!=name||state.properties!=s.properties{return Err(invalid("WorldgenAssets state mismatch"));}
                for(k,v)in &s.properties{domain.entry(k.clone()).or_default().insert(v.clone());}
                total+=1;
                if s.default&&default.replace(s.id).is_some(){return Err(invalid("multiple block defaults"));}
            }
            domains.insert(name.clone(),domain);defaults.insert(name,default.ok_or_else(||invalid("block default absent"))?);
        }
        if total!=assets.transforms.len(){return Err(invalid("WorldgenAssets state count mismatch"));}
        let mut raw=BTreeMap::new();
        for name in archive.entries.keys(){
            if let Some(id)=name.strip_prefix("data/minecraft/tags/block/").and_then(|s|s.strip_suffix(".json")){
                let v:BlockTagFile=serde_json::from_slice(&archive.member(name,MIB)?)?;
                if raw.insert(format!("minecraft:{id}"),v.values).is_some(){return Err(invalid("duplicate block tag"));}
            }
        }
        fn expand(id:&str,raw:&BTreeMap<String,Vec<String>>,defaults:&BTreeMap<String,u32>,
            resolved:&mut BTreeMap<String,BTreeSet<String>>,active:&mut BTreeSet<String>)->FeatureResult<BTreeSet<String>>{
            if let Some(v)=resolved.get(id){return Ok(v.clone());}
            if active.len()>=MAX_RECURSION||!active.insert(id.to_owned()){return Err(invalid("cyclic/overdeep block tag"));}
            let mut out=BTreeSet::new();
            for value in raw.get(id).ok_or_else(||invalid(format!("unknown block tag {id}")))?{
                if let Some(tag)=value.strip_prefix('#'){out.extend(expand(tag,raw,defaults,resolved,active)?);}
                else if defaults.contains_key(value){out.insert(value.clone());}
                else{return Err(invalid(format!("unknown tag block {value}")));}
            }
            active.remove(id);resolved.insert(id.to_owned(),out.clone());Ok(out)
        }
        let mut tags=BTreeMap::new();
        for id in raw.keys(){expand(id,&raw,&defaults,&mut tags,&mut BTreeSet::new())?;}
        // TagLoader.tryBuildTag uses LinkedHashSet and List.copyOf. Preserve
        // the flattened encounter order for HolderSet random selection.
        fn ordered(id:&str,raw:&BTreeMap<String,Vec<String>>,memo:&mut BTreeMap<String,Vec<String>>,
            active:&mut BTreeSet<String>)->FeatureResult<Vec<String>>{
            if let Some(v)=memo.get(id){return Ok(v.clone());}
            if active.len()>=MAX_RECURSION||!active.insert(id.to_owned()){return Err(invalid("cyclic ordered block tag"));}
            let mut out=Vec::new();let mut seen=BTreeSet::new();
            for value in raw.get(id).ok_or_else(||invalid(format!("unknown ordered block tag {id}")))?{
                let members=if let Some(tag)=value.strip_prefix('#'){ordered(tag,raw,memo,active)?}else{vec![value.clone()]};
                for name in members{if seen.insert(name.clone()){out.push(name);}}
            }
            active.remove(id);memo.insert(id.to_owned(),out.clone());Ok(out)
        }
        let mut tag_order=BTreeMap::new();for id in raw.keys(){ordered(id,&raw,&mut tag_order,&mut BTreeSet::new())?;}
        let biome_params:Value=serde_json::from_slice(&read_pinned(&reports_dir.join("biome_parameters/minecraft/overworld.json"),16*MIB,BIOME_PARAMS_SHA)?)?;
        let mut overworld_biomes=Vec::new();let mut seen=BTreeSet::new();
        for row in array(get(&biome_params,"biomes")?)?{
            let id=string(get(row,"biome")?)?;
            if !assets.registries["biome"].contains_key(id){return Err(invalid(format!("unknown official parameter biome {id}")));}
            if seen.insert(id.to_owned()){overworld_biomes.push(id.to_owned());}
        }
        let registry:Value=serde_json::from_slice(&read_pinned(&reports_dir.join("registries.json"),4*MIB,REGISTRIES_SHA)?)?;
        let mut types=BTreeMap::new();
        for k in ["feature_type","trunk_placer_type","foliage_placer_type","block_state_provider_type","tree_decorator_type","placement_modifier_type"]{
            let key=format!("minecraft:worldgen/{k}");
            let set=obj(get(get(&registry,&key)?,"entries")?)?.keys().cloned().collect::<BTreeSet<_>>();
            types.insert(k.to_owned(),set);
        }
        // The caller can construct WorldgenAssets manually; bind the exact
        // raw registries used by this module to the same pinned archive.
        for registry_name in ["feature","placed_feature","block_state_provider","biome"]{
            let stored=assets.registries.get(registry_name).ok_or_else(||invalid(format!("missing {registry_name} registry")))?;
            let prefix=format!("data/minecraft/worldgen/{registry_name}/");
            let mut count=0usize;
            for path in archive.entries.keys(){
                if let Some(id)=path.strip_prefix(&prefix).and_then(|s|s.strip_suffix(".json")){
                    let json:Value=serde_json::from_slice(&archive.member(path,4*MIB)?)?;
                    if stored.get(&format!("minecraft:{id}"))!=Some(&json){return Err(invalid(format!("WorldgenAssets registry differs from pinned JAR: {path}")));}
                    count+=1;
                }
            }
            if count!=stored.len(){return Err(invalid(format!("WorldgenAssets {registry_name} count differs from JAR")));}
        }
        let configured=assets.registries.get("feature").ok_or_else(||invalid("actual feature registry missing"))?;
        let placed=assets.registries.get("placed_feature").ok_or_else(||invalid("placed feature registry missing"))?;
        for (id,row) in configured{
            if !types["feature_type"].contains(string(get(row,"type")?)?){return Err(invalid(format!("unknown feature type {id}")));}
        }
        for (id,row) in placed{
            if !configured.contains_key(string(get(row,"feature")?)?){return Err(invalid(format!("unresolved placed feature {id}")));}
            for m in array(get(row,"placement")?)?{
                if !types["placement_modifier_type"].contains(string(get(m,"type")?)?){return Err(invalid(format!("unknown placement modifier {id}")));}
            }
        }
        let counts=FeatureAssetCounts{configured:configured.len(),placed:placed.len(),block_tags:tags.len(),
            feature_types:types["feature_type"].len(),trunk_types:types["trunk_placer_type"].len(),
            foliage_types:types["foliage_placer_type"].len(),provider_types:types["block_state_provider_type"].len(),
            decorator_types:types["tree_decorator_type"].len(),modifier_types:types["placement_modifier_type"].len()};
        Ok(Self{assets,defaults,tags,types,tag_order,domains,overworld_biomes,feature_noise:parking_lot::Mutex::new(BTreeMap::new()),biome_info:LegacyGradient::new(&mut LegacyNoiseRandom::new(2345),0.0),counts})
    }
    pub fn registered_types(&self,registry:&str)->Option<&BTreeSet<String>>{self.types.get(registry)}
    pub fn block_tags(&self)->&BTreeMap<String,BTreeSet<String>>{&self.tags}
    fn state(&self,id:u32)->FeatureResult<&ExactBlockState>{self.assets.transforms.describe(id).ok_or_else(||invalid(format!("unknown block state {id}")))}
    fn default(&self,name:&str)->FeatureResult<u32>{self.defaults.get(name).copied().ok_or_else(||invalid(format!("unknown block {name}")))}
    fn with_properties(&self,id:u32,props:impl IntoIterator<Item=(String,String)>)->FeatureResult<u32>{
        let mut state=self.state(id)?.clone();
        for(k,v)in props{if !state.properties.contains_key(&k){return Err(invalid(format!("{} missing property {k}",state.name)));}state.properties.insert(k,v);}
        self.assets.transforms.resolve_exact(&state).ok_or_else(||invalid(format!("unresolved exact block {state:?}")))
    }
    fn property(&self,id:u32,k:&str,v:&str)->FeatureResult<u32>{self.with_properties(id,[(k.to_owned(),v.to_owned())])}
    fn state_spec(&self,v:&Value)->FeatureResult<u32>{
        if let Some(n)=v.as_str(){return self.default(n);}
        let id=self.default(string(get(v,"id")?)?)?;
        if let Some(props)=v.get("properties"){
            self.with_properties(id,obj(props)?.iter().map(|(k,v)|Ok((k.clone(),string(v)?.to_owned()))).collect::<FeatureResult<Vec<_>>>()?)
        }else{Ok(id)}
    }
    fn in_tag(&self,id:u32,tag:&str)->FeatureResult<bool>{
        let name=&self.state(id)?.name;
        Ok(self.tags.get(tag.trim_start_matches('#')).ok_or_else(||invalid(format!("unknown actual block tag {tag}")))?.contains(name))
    }
    fn air(&self,id:u32)->FeatureResult<bool>{Ok(matches!(self.state(id)?.name.as_str(),"minecraft:air"|"minecraft:cave_air"|"minecraft:void_air"))}
    fn tree_replaceable(&self,id:u32)->FeatureResult<bool>{Ok(self.air(id)?||self.in_tag(id,"minecraft:replaceable_by_trees")?)}
    fn configured(&self,id:&str)->FeatureResult<&Value>{self.assets.registries["feature"].get(id).ok_or_else(||invalid(format!("unknown configured feature {id}")))}
    fn placed(&self,id:&str)->FeatureResult<&Value>{self.assets.registries["placed_feature"].get(id).ok_or_else(||invalid(format!("unknown placed feature {id}")))}
}

// ChunkGenerator constructs WorldgenRandom over XoroshiroRandomSource;
// its inherited BitRandomSource methods consume HIGH bits of each nextLong.
// In particular, nextInt(bound) is NOT WorldgenRandom::next_bounded from the
// direct Xoroshiro source. Match Java wrapping arithmetic for the seed.
#[derive(Clone,Debug)]
pub struct FeatureRandom{source:WorldgenRandom}
impl FeatureRandom{
    pub fn from_seed(seed:i64)->Self{Self{source:WorldgenRandom::from_seed(seed)}}
    fn bits(&mut self,n:u32)->i32{(self.source.next_long()>>(64-n)) as i32}
    pub fn next_long(&mut self)->i64{(i64::from(self.bits(32))<<32).wrapping_add(i64::from(self.bits(32)))}
    pub fn next_int(&mut self,bound:i32)->FeatureResult<i32>{
        if bound<=0{return Err(invalid("random positive bound"));}
        if bound&(bound-1)==0{return Ok(((i64::from(bound)*i64::from(self.bits(31)))>>31) as i32);}
        loop{let bits=self.bits(31);let val=bits%bound;if bits.wrapping_sub(val).wrapping_add(bound-1)>=0{return Ok(val);}}
    }
    pub fn next_float(&mut self)->f32{self.bits(24) as f32*(1.0/16_777_216.0)}
    pub fn next_double(&mut self)->f64{((i64::from(self.bits(26))<<27)+i64::from(self.bits(27))) as f64*(1.0/9_007_199_254_740_992.0)}
    pub fn decoration_seed(world_seed:i64,block_x:i32,block_z:i32)->i64{
        let mut r=Self::from_seed(world_seed);let a=r.next_long()|1;let b=r.next_long()|1;
        i64::from(block_x).wrapping_mul(a).wrapping_add(i64::from(block_z).wrapping_mul(b))^world_seed
    }
    pub fn feature_seed(decoration_seed:i64,feature_index:i32,step_index:i32)->i64{
        decoration_seed.wrapping_add(i64::from(feature_index)).wrapping_add(i64::from(step_index.wrapping_mul(10_000)))
    }
}
#[derive(Clone,Copy,Debug,PartialEq,Eq,PartialOrd,Ord)]
pub struct Pos{pub x:i32,pub y:i32,pub z:i32}
impl Pos{
    pub const fn new(x:i32,y:i32,z:i32)->Self{Self{x,y,z}}
    fn offset(self,dx:i32,dy:i32,dz:i32)->FeatureResult<Self>{
        Ok(Self{x:self.x.checked_add(dx).ok_or_else(||invalid("x coordinate overflow"))?,
            y:self.y.checked_add(dy).ok_or_else(||invalid("y coordinate overflow"))?,
            z:self.z.checked_add(dz).ok_or_else(||invalid("z coordinate overflow"))?})
    }
    fn chunk(self)->(i32,i32){(self.x.div_euclid(16),self.z.div_euclid(16))}
    fn local(self)->(usize,usize){(self.x.rem_euclid(16) as usize,self.z.rem_euclid(16) as usize)}
}
#[derive(Clone,Copy,Debug,PartialEq,Eq,PartialOrd,Ord)]
pub enum Face{Down,Up,North,South,West,East}
impl Face{
    pub fn offset(self,p:Pos)->FeatureResult<Pos>{let(x,y,z)=match self{Self::Down=>(0,-1,0),Self::Up=>(0,1,0),Self::North=>(0,0,-1),Self::South=>(0,0,1),Self::West=>(-1,0,0),Self::East=>(1,0,0)};p.offset(x,y,z)}
    pub const fn opposite(self)->Self{match self{Self::Down=>Self::Up,Self::Up=>Self::Down,Self::North=>Self::South,Self::South=>Self::North,Self::West=>Self::East,Self::East=>Self::West}}
    pub const fn key(self)->&'static str{match self{Self::Down=>"down",Self::Up=>"up",Self::North=>"north",Self::South=>"south",Self::East=>"east",Self::West=>"west"}}
}
const SIX:[Face;6]=[Face::Down,Face::Up,Face::North,Face::South,Face::West,Face::East];
const TREE_VINES:[Face;4]=[Face::West,Face::East,Face::North,Face::South];

/// Actual caller-owned generated chunks. Missing neighbors are errors,
/// never synthesized air or implicit loads. The stored section layout
/// spans the Overworld range, while a caller can specify narrower official
/// build and noise-generator heights (e.g. Nether/End).
#[derive(Debug)]
pub struct DecorationRegion{
    chunks:BTreeMap<(i32,i32),DecodedChunk>,sea_level:i32,postprocess:BTreeSet<Pos>,
    build_height:std::ops::Range<i32>,generation_height:std::ops::Range<i32>,
}
impl DecorationRegion{
    pub fn new(chunks:BTreeMap<(i32,i32),DecodedChunk>,sea_level:i32)->FeatureResult<Self>{
        Self::with_height_context(chunks,sea_level,MIN_Y..MAX_Y_EXCLUSIVE,MIN_Y..MAX_Y_EXCLUSIVE)
    }
    /// WorldGenerationContext stores generator/level intersection for
    /// VerticalAnchor; writes still respect the actual level build range.
    /// Do not infer either range from biome or sea level.
    pub fn with_height_context(chunks:BTreeMap<(i32,i32),DecodedChunk>,sea_level:i32,
        build_height:std::ops::Range<i32>,generation_height:std::ops::Range<i32>)->FeatureResult<Self>{
        if chunks.is_empty()||chunks.iter().any(|(&(x,z),c)|c.chunk_x!=x||c.chunk_z!=z){return Err(invalid("generated region coordinates"));}
        if build_height.start<MIN_Y||build_height.end>MAX_Y_EXCLUSIVE||build_height.start>=build_height.end
            ||build_height.start.rem_euclid(16)!=0||build_height.end.rem_euclid(16)!=0
            ||generation_height.start<build_height.start||generation_height.end>build_height.end
            ||generation_height.start>=generation_height.end{return Err(invalid("generated height context"));}
        Ok(Self{chunks,sea_level,postprocess:BTreeSet::new(),build_height,generation_height})
    }
    pub(crate) fn build_bounds(&self)->std::ops::Range<i32>{self.build_height.clone()}
    fn in_height(&self,p:Pos)->bool{self.build_height.contains(&p.y)}
    pub fn chunks(&self)->&BTreeMap<(i32,i32),DecodedChunk>{&self.chunks}
    pub fn postprocessing(&self)->&BTreeSet<Pos>{&self.postprocess}
    pub fn into_parts(self)->(BTreeMap<(i32,i32),DecodedChunk>,BTreeSet<Pos>){(self.chunks,self.postprocess)}
    pub fn state_at(&self,p:Pos)->FeatureResult<u32>{
        if !self.in_height(p){return Err(FeatureError::Outside(p));}
        let c=self.chunks.get(&p.chunk()).ok_or(FeatureError::MissingChunk(p.chunk()))?;
        let(x,z)=p.local();Ok(c.get_block(x,p.y,z))
    }
    pub fn biome_at(&self,p:Pos)->FeatureResult<&str>{
        if !self.in_height(p){return Err(FeatureError::Outside(p));}
        let c=self.chunks.get(&p.chunk()).ok_or(FeatureError::MissingChunk(p.chunk()))?;
        let(x,z)=p.local();let sec=((p.y>>4)-MIN_SECTION_Y) as usize;
        Ok(c.sections[sec].biomes.get_biome(x>>2,((p.y&15) as usize)>>2,z>>2))
    }
    fn contains_entity(&self,p:Pos)->FeatureResult<bool>{
        let c=self.chunks.get(&p.chunk()).ok_or(FeatureError::MissingChunk(p.chunk()))?;
        let(x,z)=p.local();
        Ok(c.block_entities.iter().any(|b|usize::from(b.local_x)==x&&i32::from(b.y)==p.y&&usize::from(b.local_z)==z))
    }
}
/// One real staged postimage. Commit validation is complete before touching
/// chunk storage. No native BE/NBT/outbox authority is fabricated.
struct FeatureTxn<'r,'a>{region:&'r mut DecorationRegion,data:&'r OfficialFeatureData<'a>,writes:BTreeMap<Pos,u32>,postprocess:BTreeSet<Pos>}
impl<'r,'a>FeatureTxn<'r,'a>{
    fn new(region:&'r mut DecorationRegion,data:&'r OfficialFeatureData<'a>)->Self{Self{region,data,writes:BTreeMap::new(),postprocess:BTreeSet::new()}}
    fn read(&self,p:Pos)->FeatureResult<u32>{let id=match self.writes.get(&p){Some(v)=>*v,None=>self.region.state_at(p)?};self.data.state(id)?;Ok(id)}
    fn write(&mut self,p:Pos,id:u32)->FeatureResult<()>{
        self.data.state(id)?;let old=self.read(p)?;
        if old==id{return Ok(());}
        if self.region.contains_entity(p)?{return Err(FeatureError::BlockEntity(p));}
        if self.writes.len()>=MAX_ATTEMPT_WRITES&&!self.writes.contains_key(&p){return Err(FeatureError::Capacity("block changes"));}
        if self.region.state_at(p)?==id{self.writes.remove(&p);}else{self.writes.insert(p,id);}
        Ok(())
    }
    fn mark_postprocess(&mut self,p:Pos)->FeatureResult<()>{
        self.read(p)?;
        if self.postprocess.len()>=MAX_ATTEMPT_WRITES&&!self.postprocess.contains(&p){return Err(FeatureError::Capacity("postprocess positions"));}
        self.postprocess.insert(p);Ok(())
    }
    fn discard(&mut self){self.writes.clear();self.postprocess.clear();}
    fn commit(&mut self)->FeatureResult<(usize,usize)>{
        for (&p,&id) in &self.writes{
            self.data.state(id)?;self.data.state(self.region.state_at(p)?)?;
            if self.region.contains_entity(p)?{return Err(FeatureError::BlockEntity(p));}
        }
        for &p in &self.postprocess{self.region.state_at(p)?;}
        let count=self.writes.len();let effects=self.postprocess.len();
        for(p,id) in std::mem::take(&mut self.writes){
            // All keys were checked under this exclusive region borrow.
            let c=self.region.chunks.get_mut(&p.chunk()).ok_or(FeatureError::MissingChunk(p.chunk()))?;
            let(x,z)=p.local();c.set_block(x,p.y,z,id);
        }
        self.region.postprocess.append(&mut self.postprocess);Ok((count,effects))
    }
}

impl Face{
    fn parse(v:&str)->FeatureResult<Self>{match v{
        "down"=>Ok(Self::Down),"up"=>Ok(Self::Up),"north"=>Ok(Self::North),"south"=>Ok(Self::South),
        "west"=>Ok(Self::West),"east"=>Ok(Self::East),_=>Err(invalid("unknown direction"))
    }}
    fn axis(self)->&'static str{match self{Self::Up|Self::Down=>"y",Self::North|Self::South=>"z",Self::West|Self::East=>"x"}}
}
fn inclusive(r:&mut FeatureRandom,min:i32,max:i32)->FeatureResult<i32>{
    let bound=max.checked_sub(min).and_then(|v|v.checked_add(1)).filter(|&v|v>0).ok_or_else(||invalid("integer provider interval"))?;
    min.checked_add(r.next_int(bound)?).ok_or_else(||invalid("integer provider overflow"))
}
fn weighted<'a>(r:&mut FeatureRandom,entries:&'a[Value])->FeatureResult<&'a Value>{
    if entries.is_empty(){return Err(invalid("empty weighted provider"));}
    let mut total=0i32;
    for e in entries{let w=int(get(e,"weight")?)?;if w<=0{return Err(invalid("nonpositive weight"));}total=total.checked_add(w).ok_or_else(||invalid("weight overflow"))?;}
    let mut n=r.next_int(total)?;
    for e in entries{let w=int(get(e,"weight")?)?;if n<w{return get(e,"data");}n-=w;}
    Err(invalid("weighted provider invariant"))
}
fn sample_int(r:&mut FeatureRandom,v:&Value,depth:usize)->FeatureResult<i32>{
    if depth>MAX_RECURSION{return Err(FeatureError::Capacity("integer provider recursion"));}
    if v.is_number(){return int(v);}
    match string(get(v,"type")?)?{
        "minecraft:constant"=>int(get(v,"value")?),
        "minecraft:uniform"=>inclusive(r,int(get(v,"min_inclusive")?)?,int(get(v,"max_inclusive")?)?),
        "minecraft:weighted_list"=>{let chosen=weighted(r,array(get(v,"distribution")?)?)?;sample_int(r,chosen,depth+1)},
        "minecraft:clamped"=>{
            let lo=int(get(v,"min_inclusive")?)?;let hi=int(get(v,"max_inclusive")?)?;
            if lo>hi{return Err(invalid("clamped inverted interval"));}
            Ok(sample_int(r,get(v,"source")?,depth+1)?.clamp(lo,hi))
        }
        "minecraft:biased_to_bottom"=>{
            let lo=int(get(v,"min_inclusive")?)?;let hi=int(get(v,"max_inclusive")?)?;
            let span=hi.checked_sub(lo).and_then(|v|v.checked_add(1)).filter(|&v|v>0).ok_or_else(||invalid("biased interval"))?;
            let inner=r.next_int(span)?+1;Ok(lo+r.next_int(inner)?)
        }
        "minecraft:trapezoid"=>{
            let lo=int(get(v,"min")?)?;let hi=int(get(v,"max")?)?;let plateau=int(get(v,"plateau")?)?;
            let span=hi.checked_sub(lo).filter(|&v|v>=0).ok_or_else(||invalid("trapezoid interval"))?;
            if plateau<0||plateau>span{return Err(invalid("trapezoid plateau"));}
            // MC 26.3 TrapezoidInt has a distinct symmetric triangle draw order.
            if plateau==0&&hi.checked_neg()==Some(lo){return Ok(r.next_int(hi+1)?-r.next_int(hi+1)?);}
            if plateau==span{return inclusive(r,lo,hi);}
            let a=(span-plateau)/2;let b=span-a;
            Ok(lo+r.next_int(b+1)?+r.next_int(a+1)?)
        }
        ty=>Err(missing(format!("integer provider {ty}"))),
    }
}
fn sample_height(r:&mut FeatureRandom,v:&Value,region:&DecorationRegion,depth:usize)->FeatureResult<i32>{
    if depth>MAX_RECURSION{return Err(FeatureError::Capacity("height provider recursion"));}
    fn anchor(v:&Value,region:&DecorationRegion)->FeatureResult<i32>{
        let a=obj(v)?;if a.len()!=1{return Err(invalid("height anchor shape"));}
        let(k,v)=a.iter().next().ok_or_else(||invalid("height anchor absent"))?;let n=int(v)?;
        match k.as_str(){
            "absolute"=>Ok(n),
            "above_bottom"=>region.generation_height.start.checked_add(n).ok_or_else(||invalid("height anchor overflow")),
            "below_top"=>(region.generation_height.end-1).checked_sub(n).ok_or_else(||invalid("height anchor overflow")),
            "relative_to_sea_level"=>region.sea_level.checked_add(n).ok_or_else(||invalid("height anchor overflow")),
            _=>Err(invalid("unknown anchor")),
        }
    }
    if let Some(kind)=v.get("type"){
        match string(kind)?{
            "minecraft:constant"=>anchor(get(v,"value")?,region),
            "minecraft:uniform"=>inclusive(r,anchor(get(v,"min_inclusive")?,region)?,anchor(get(v,"max_inclusive")?,region)?),
            "minecraft:weighted_list"=>{let chosen=weighted(r,array(get(v,"distribution")?)?)?;sample_height(r,chosen,region,depth+1)}
            "minecraft:trapezoid"=>{
                let lo=anchor(get(v,"min_inclusive")?,region)?;let hi=anchor(get(v,"max_inclusive")?,region)?;
                let plateau=int_field(v,"plateau",0)?;let span=hi.checked_sub(lo).filter(|&v|v>=0).ok_or_else(||invalid("height trapezoid interval"))?;
                if plateau<0{return Err(invalid("height plateau"));}
                if plateau>=span{return inclusive(r,lo,hi);}
                let a=(span-plateau)/2;let b=span-a;Ok(lo+r.next_int(b+1)?+r.next_int(a+1)?)
            }
            ty=>Err(missing(format!("height provider {ty}"))),
        }
    }else{anchor(v,region)}
}
fn holder_matches(data:&OfficialFeatureData<'_>,id:u32,v:&Value)->FeatureResult<bool>{
    if let Some(s)=v.as_str(){
        if s.starts_with('#'){return data.in_tag(id,s);}
        return Ok(data.state(id)?.name==s);
    }
    for k in array(v)?{if holder_matches(data,id,k)?{return Ok(true);}}
    Ok(false)
}
fn predicate(tx:&FeatureTxn<'_, '_>,v:&Value,origin:Pos,depth:usize)->FeatureResult<bool>{
    if depth>MAX_RECURSION{return Err(FeatureError::Capacity("block predicate depth"));}
    let p=if let Some(o)=v.get("offset"){
        let a=array(o)?;if a.len()!=3{return Err(invalid("predicate offset length"));}
        origin.offset(int(&a[0])?,int(&a[1])?,int(&a[2])?)?
    }else{origin};
    match string(get(v,"type")?)?{
        "minecraft:true"=>Ok(true),
        "minecraft:inside_world_bounds"=>Ok(tx.region.in_height(p)&&tx.region.chunks.contains_key(&p.chunk())),
        "minecraft:matching_blocks"=>holder_matches(tx.data,tx.read(p)?,get(v,"blocks")?),
        "minecraft:matching_block_tag"=>tx.data.in_tag(tx.read(p)?,string(get(v,"tag")?)?),
        "minecraft:not"=>Ok(!predicate(tx,get(v,"predicate")?,p,depth+1)?),
        "minecraft:all_of"=>{
            for node in array(get(v,"predicates")?)?{if !predicate(tx,node,p,depth+1)?{return Ok(false);}}Ok(true)
        }
        "minecraft:any_of"=>{
            for node in array(get(v,"predicates")?)?{if predicate(tx,node,p,depth+1)?{return Ok(true);}}Ok(false)
        }
        "minecraft:matching_biomes"=>{
            let b=tx.region.biome_at(p)?;
            let h=get(v,"biomes")?;
            if let Some(s)=h.as_str(){
                if s.starts_with('#'){return Err(missing("biome tag predicate"));}return Ok(s==b);
            }
            Ok(array(h)?.iter().any(|v|v.as_str()==Some(b)))
        }
        "minecraft:would_survive"=>{
            let state=tx.data.state_spec(get(v,"state")?)?;
            vegetation_survives(tx,p,state)
        }
        ty=>Err(missing(format!("block predicate {ty}; requires exact native state semantics"))),
    }
}
fn sample_state(tx:&FeatureTxn<'_, '_>,r:&mut FeatureRandom,v:&Value,p:Pos,depth:usize)->FeatureResult<Option<u32>>{
    if depth>MAX_RECURSION{return Err(FeatureError::Capacity("state provider recursion"));}
    if let Some(id)=v.as_str(){
        if let Some(provider)=tx.data.assets.registries.get("block_state_provider").and_then(|r|r.get(id)){
            return sample_state(tx,r,provider,p,depth+1);
        }
        return tx.data.state_spec(v).map(Some);
    }
    if v.get("type").is_none(){return tx.data.state_spec(v).map(Some);}
    match string(get(v,"type")?)?{
        "minecraft:simple"=>tx.data.state_spec(get(v,"state")?).map(Some),
        "minecraft:weighted"=>tx.data.state_spec(weighted(r,array(get(v,"entries")?)?)?).map(Some),
        "minecraft:random_block"=>{
            let b=get(v,"blocks")?;
            let members=if let Some(id)=b.as_str(){
                if let Some(tag)=id.strip_prefix('#'){tx.data.tag_order.get(tag).cloned().ok_or_else(||invalid(format!("unknown ordered tag {tag}")))?}
                else{vec![id.to_owned()]}
            }else{array(b)?.iter().map(|v|Ok(string(v)?.to_owned())).collect::<FeatureResult<Vec<_>>>()?};
            if members.is_empty(){return Ok(None);}
            let len=i32::try_from(members.len()).map_err(|_|invalid("block holder size"))?;
            tx.data.default(&members[r.next_int(len)? as usize]).map(Some)
        }
        "minecraft:copy_properties"=>{
            let Some(mut id)=sample_state(tx,r,get(v,"source")?,p,depth+1)?else{return Ok(None);};
            let old=tx.read(p)?;let base=tx.data.state(id)?;let current=tx.data.state(old)?;
            if base.name==current.name{return Ok(Some(old));}
            let base_domain=&tx.data.domains[&base.name];let source_domain=&tx.data.domains[&current.name];
            for (name,value) in &current.properties{
                let Some(target_values)=base_domain.get(name)else{continue;};
                let Some(source_values)=source_domain.get(name)else{continue;};
                if target_values!=source_values{continue;}
                let bools=target_values.len()==2&&target_values.contains("true")&&target_values.contains("false");
                let integers=target_values.iter().all(|v|v.parse::<i32>().is_ok());
                // Property.equals includes Java value class; equal textual
                // enum domains alone cannot prove shared cross-block identity.
                if !bools&&!integers{return Err(missing(format!("copy-properties enum class identity {name}")));}
                id=tx.data.property(id,name,value)?;
            }Ok(Some(id))
        }
        "minecraft:noise"|"minecraft:noise_threshold"|"minecraft:dual_noise"=>
            noise_provider(tx.data,r,v,p,string(get(v,"type")?)?).map(Some),
        "minecraft:rotated"=>{
            // RotatedBlockProvider samples Direction.values() first, then
            // its nested provider, then uses axis/facing/horizontal_facing.
            let face=match v.get("direction"){Some(d)=>Face::parse(string(d)?)?,None=>SIX[r.next_int(6)? as usize]};
            let Some(mut id)=sample_state(tx,r,get(v,"state")?,p,depth+1)?else{return Ok(None);};
            if tx.data.state(id)?.properties.contains_key("axis"){id=tx.data.property(id,"axis",face.axis())?;}
            if tx.data.state(id)?.properties.contains_key("facing"){
                let state=tx.data.state(id)?.clone();
                // trySetValue only changes the concrete property's accepted enum.
                let mut candidate=state;candidate.properties.insert("facing".into(),face.key().into());
                if let Some(known)=tx.data.assets.transforms.resolve_exact(&candidate){id=known;}
            }
            Ok(Some(id))
        }
        "minecraft:randomized_int"=>{
            let Some(id)=sample_state(tx,r,get(v,"source")?,p,depth+1)?else{return Ok(None);};
            let prop=string(get(v,"property")?)?;
            if !tx.data.state(id)?.properties.get(prop).is_some_and(|v|v.parse::<i32>().is_ok()){return Ok(Some(id));}
            let value=sample_int(r,get(v,"values")?,depth+1)?;
            tx.data.property(id,prop,&value.to_string()).map(Some)
        }
        "minecraft:rule_based"=>{
            for rule in array(get(v,"rules")?)?{
                if predicate(tx,get(rule,"if_true")?,p,0)?{return sample_state(tx,r,get(rule,"then")?,p,depth+1);}
            }
            match v.get("fallback"){Some(f)=>sample_state(tx,r,f,p,depth+1),None=>Ok(None)}
        }
        ty=>Err(missing(format!("state provider {ty}"))),
    }
}
// DoublePlantBlock and its ordinary tall flower/grass subclasses use
// VegetationBlock::mayPlaceOn (the official supports_vegetation tag).
// Special aquatic/dripleaf/pitcher and other custom survival rules are not
// inferred from a name suffix or from the mere presence of half=lower.
fn ordinary_double_plant(name:&str)->bool{matches!(name,
    "minecraft:tall_grass"|"minecraft:large_fern"|"minecraft:sunflower"|"minecraft:lilac"|"minecraft:rose_bush"|"minecraft:peony")}
fn ordinary_vegetation(name:&str)->bool{
    ordinary_double_plant(name)||matches!(name,"minecraft:short_grass"|"minecraft:fern"|"minecraft:oak_sapling"|"minecraft:birch_sapling"|"minecraft:spruce_sapling"|"minecraft:jungle_sapling"|"minecraft:acacia_sapling"|"minecraft:dark_oak_sapling"|"minecraft:cherry_sapling"|"minecraft:pale_oak_sapling"|
        "minecraft:dandelion"|"minecraft:poppy"|"minecraft:azure_bluet"|"minecraft:oxeye_daisy"|
        "minecraft:cornflower"|"minecraft:allium"|"minecraft:red_tulip"|"minecraft:orange_tulip"|
        "minecraft:white_tulip"|"minecraft:pink_tulip")
}
fn vegetation_survives(tx:&FeatureTxn<'_, '_>,p:Pos,id:u32)->FeatureResult<bool>{
    let state=tx.data.state(id)?;
    if !ordinary_vegetation(&state.name){return Err(missing(format!("survival rule for {}",state.name)));}
    let below=tx.read(Face::Down.offset(p)?)?;
    if ordinary_double_plant(&state.name)&&state.properties.get("half").is_some_and(|v|v=="upper"){
        let b=tx.data.state(below)?;
        return Ok(b.name==state.name&&b.properties.get("half").is_some_and(|v|v=="lower"));
    }
    tx.data.in_tag(below,"minecraft:supports_vegetation")
}
fn simple_block(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,v:&Value,p:Pos)->FeatureResult<bool>{
    let Some(id)=sample_state(tx,r,get(v,"to_place")?,p,0)?else{return Ok(false);};
    let state=tx.data.state(id)?;
    if matches!(state.name.as_str(),"minecraft:sea_pickle"|"minecraft:seagrass"|"minecraft:tall_seagrass"){
        let plan=crate::worldgen_features_ext::stage_aquatic(tx.data.assets,&*tx.region,&tx.writes,&mut r.source,v,[p.x,p.y,p.z],id)
            .map_err(|e|missing(e.to_string()))?;
        return apply_extended(tx,plan);
    }
    if !vegetation_survives(tx,p,id)?{return Ok(false);}
    if bool_field(v,"schedule_tick",false)?{return Err(missing("simple block scheduled tick publication"));}
    if ordinary_double_plant(&state.name){
        // Java SimpleBlockFeature checks upper cell before DoublePlantBlock
        // places both halves. Ordinary dry plants have no matching non-air
        // fluid exception supported here, so only air is accepted above.
        let above=Face::Up.offset(p)?;
        if !tx.region.in_height(above){return Ok(false);}
        let upper_old=tx.read(above)?;
        if !tx.data.air(upper_old)?{return Err(missing("double plant non-air upper replacement semantics"));}
        let lower=tx.data.property(id,"half","lower")?;
        let upper=tx.data.property(id,"half","upper")?;
        tx.write(p,lower)?;tx.write(above,upper)?;Ok(true)
    }else{
        tx.write(p,id)?;Ok(true)
    }
}

const HORIZONTAL:[Face;4]=[Face::North,Face::East,Face::South,Face::West];
fn water_source(data:&OfficialFeatureData<'_>,id:u32)->FeatureResult<bool>{
    let s=data.state(id)?;
    Ok((s.name=="minecraft:water"&&s.properties.get("level").is_some_and(|v|v=="0"))||
        s.properties.get("waterlogged").is_some_and(|v|v=="true")||
        matches!(s.name.as_str(),"minecraft:seagrass"|"minecraft:tall_seagrass"|"minecraft:kelp"|"minecraft:kelp_plant"|"minecraft:bubble_column"))
}
/// Six-neighbor propagation through actual leaf states, seeded by the
/// official prevents_nearby_leaf_decay tag (which itself references logs).
/// The newly placed leaves are reset to the shortest distance or 7; existing
/// leaves may only be brought closer to new support, not made persistent.
fn update_leaf_distance(tx:&mut FeatureTxn<'_, '_>,logs:&BTreeSet<Pos>,leaves:&BTreeSet<Pos>)->FeatureResult<()>{
    let mut discovered=BTreeSet::new();let mut frontier=VecDeque::new();let mut supports=logs.clone();
    for &p in leaves{if discovered.insert(p){frontier.push_back((p,0u8));}}
    while let Some((p,d))=frontier.pop_front(){
        if discovered.len()>MAX_ATTEMPT_WRITES{return Err(FeatureError::Capacity("leaf neighborhood"));}
        for face in SIX{
            let q=face.offset(p)?;
            if !tx.region.in_height(q){continue;}
            let id=tx.read(q)?;
            if tx.data.in_tag(id,"minecraft:prevents_nearby_leaf_decay")?{supports.insert(q);}
            else if d<5&&tx.data.state(id)?.properties.contains_key("distance")&&discovered.insert(q){
                frontier.push_back((q,d+1));
            }
        }
    }
    let mut distances=BTreeMap::new();let mut bfs=VecDeque::new();
    for p in supports{distances.insert(p,0u8);bfs.push_back(p);}
    while let Some(p)=bfs.pop_front(){
        let d=distances[&p];if d>=6{continue;}
        for face in SIX{
            let q=face.offset(p)?;
            if !discovered.contains(&q)||distances.contains_key(&q){continue;}
            distances.insert(q,d+1);bfs.push_back(q);
        }
    }
    for p in discovered{
        let id=tx.read(p)?;let current=tx.data.state(id)?;
        let prior=current.properties.get("distance").and_then(|v|v.parse::<u8>().ok()).ok_or_else(||invalid("leaf distance property"))?;
        if !(1..=7).contains(&prior){return Err(invalid("leaf distance bound"));}
        let distance=distances.get(&p).copied().unwrap_or(7);
        let is_new=leaves.contains(&p);
        let distance=if is_new{distance}else{distance.min(prior)};
        let mut after=tx.data.property(id,"distance",&distance.to_string())?;
        if is_new{after=tx.data.property(after,"persistent","false")?;}
        tx.write(p,after)?;
    }
    Ok(())
}
fn vine_side(tx:&mut FeatureTxn<'_, '_>,support:Pos,outward:Face,hanging:bool)->FeatureResult<bool>{
    let p=outward.offset(support)?;if !tx.region.in_height(p){return Ok(false);}
    if !tx.data.air(tx.read(p)?)?{return Ok(false);}
    // Direction property names point FROM vine TO adjacent supporting
    // block. West of a trunk means EAST=true; start a leaf vine on the
    // leaf's side, not the cell directly under the leaf.
    let vine=tx.data.property(tx.data.default("minecraft:vine")?,outward.opposite().key(),"true")?;
    tx.write(p,vine)?;
    if hanging{
        let mut q=p;
        for _ in 0..4{
            q=Face::Down.offset(q)?;
            if !tx.region.in_height(q)||!tx.data.air(tx.read(q)?)?{break;}
            tx.write(q,vine)?;
        }
    }
    Ok(true)
}
fn tree_decorators(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,list:&[Value],logs:&BTreeSet<Pos>,leaves:&BTreeSet<Pos>)->FeatureResult<()>{
    // Actual postimage coordinates, with deterministic Y order. Java's
    // same-Y HashSet tie iteration is not proven equivalent to this local
    // BTree order; directional state semantics are exact, not full RNG parity.
    let mut log_order=logs.iter().copied().collect::<Vec<_>>();
    log_order.sort_by_key(|p|(p.y,p.x,p.z));
    let mut leaf_order=leaves.iter().copied().collect::<Vec<_>>();
    leaf_order.sort_by_key(|p|(p.y,p.x,p.z));
    for d in list{
        match string(get(d,"type")?)?{
            "minecraft:trunk_vine"=>{
                for &p in &log_order{
                    for face in TREE_VINES{if r.next_int(3)?>0{vine_side(tx,p,face,false)?;}}
                }
            }
            "minecraft:leave_vine"=>{
                let chance=probability(get(d,"probability")?)?;
                for &p in &leaf_order{
                    for face in TREE_VINES{if r.next_float()<chance{vine_side(tx,p,face,true)?;}}
                }
            }
            "minecraft:cocoa"=>{
                let chance=probability(get(d,"probability")?)?;
                if r.next_float()>=chance{continue;}
                let Some(base)=log_order.first().map(|p|p.y)else{continue;};
                for &log in &log_order{
                    if log.y-base>2{continue;}
                    if !tx.data.in_tag(tx.read(log)?,"minecraft:jungle_logs")?{return Err(invalid("cocoa support is not jungle log"));}
                    for face_toward_log in HORIZONTAL{
                        if r.next_float()>0.25{continue;}
                        let p=face_toward_log.opposite().offset(log)?;
                        if !tx.data.air(tx.read(p)?)?{continue;}
                        let age=r.next_int(3)?.to_string();
                        let id=tx.data.with_properties(tx.data.default("minecraft:cocoa")?,[
                            ("age".to_owned(),age),("facing".to_owned(),face_toward_log.key().to_owned())])?;
                        tx.write(p,id)?;
                    }
                }
            }
            ty=>return Err(missing(format!("tree decorator {ty} (native block entity/other postimage required where applicable)"))),
        }
    }
    Ok(())
}
/// FoliageAttachment's exact position, horizontal radius and foliage
/// height offsets and double-trunk normalization.
#[derive(Clone,Copy,Debug)]
struct FoliageAttachment{pos:Pos,radius:i32,height:i32,double:bool}
impl FoliageAttachment{fn new(pos:Pos,radius:i32,double:bool)->Self{Self{pos,radius,height:0,double}}}

fn place_soil(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,tree:&Value,p:Pos)->FeatureResult<()>{
    if let Some(id)=sample_state(tx,r,get(tree,"below_trunk_provider")?,p,0)?{tx.write(p,id)?;}Ok(())
}
fn place_log(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,tree:&Value,p:Pos,axis:Option<Face>,
    logs:&mut BTreeSet<Pos>)->FeatureResult<bool>{
    if !tx.region.in_height(p)||!trunk_valid_pos(tx,tree,tx.read(p)?)?{return Ok(false);}
    let mut id=sample_state(tx,r,get(tree,"trunk_provider")?,p,0)?.ok_or_else(||invalid("trunk provider yielded no state"))?;
    if !tx.data.in_tag(id,"minecraft:logs")?{return Err(missing("non-log trunk state"));}
    // Vanilla TrunkPlacer.placeLog normally uses the provider unchanged.
    // Only sideways-state modifiers (e.g. Poplar) explicitly change AXIS.
    if let Some(dir)=axis{id=tx.data.property(id,"axis",dir.axis())?;}
    tx.write(p,id)?;logs.insert(p);Ok(true)
}
fn giant_trunk(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,tree:&Value,p:Pos,h:i32,
    logs:&mut BTreeSet<Pos>)->FeatureResult<Vec<FoliageAttachment>>{
    for (x,z) in [(0,0),(1,0),(0,1),(1,1)]{place_soil(tx,r,tree,p.offset(x,-1,z)?)?;}
    for y in 0..h{
        place_log(tx,r,tree,p.offset(0,y,0)?,None,logs)?;
        if y<h-1{
            // GiantTrunkPlacer's order is E, SE, S after the NW column.
            for(x,z)in [(1,0),(1,1),(0,1)]{place_log(tx,r,tree,p.offset(x,y,z)?,None,logs)?;}
        }
    }Ok(vec![FoliageAttachment::new(p.offset(0,h,0)?,0,true)])
}
/// MC 26.3 Mth.sin/cos index the 65536 Java Math.sin table. Compute that
/// exact source expression for a selected index; no continuous-angle trig
/// substitution. Cross-runtime table-bit parity still needs an oracle.
fn feature_trig(angle:f32,cos:bool)->f32{
    const SCALE:f64=10430.378350470453;
    let index=((f64::from(angle)*SCALE+if cos{16384.0}else{0.0}) as i64)&65535;
    (index as f64/SCALE).sin() as f32
}
fn face_step(p:Pos,face:Face,n:i32)->FeatureResult<Pos>{
    let (dx,dy,dz)=match face{Face::Up=>(0,1,0),Face::Down=>(0,-1,0),Face::North=>(0,0,-1),Face::South=>(0,0,1),Face::West=>(-1,0,0),Face::East=>(1,0,0)};
    p.offset(dx*n,dy*n,dz*n)
}
fn manhattan(a:Pos,b:Pos)->i64{(i64::from(a.x)-i64::from(b.x)).abs()+(i64::from(a.y)-i64::from(b.y)).abs()+(i64::from(a.z)-i64::from(b.z)).abs()}
struct CherryBranchParams{p:Pos,h:i32,dir:Face,start:i32,above_trunk:bool}
fn cherry_branch(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,tree:&Value,cfg:&Value,
    branch:CherryBranchParams,logs:&mut BTreeSet<Pos>)->FeatureResult<FoliageAttachment>{
    let CherryBranchParams{p,h,dir,start,above_trunk}=branch;
    let end_y=h-1+sample_int(r,get(cfg,"branch_end_offset_from_top")?,0)?;
    let extra=above_trunk||end_y<start;
    let length=sample_int(r,get(cfg,"branch_horizontal_length")?,0)?+i32::from(extra);
    let initial=if extra{2}else{1};
    if length<initial||length>64||!(-64..=128).contains(&end_y){return Err(invalid("cherry branch range"));}
    let end=face_step(p,dir,length)?.offset(0,end_y,0)?;
    let mut q=p.offset(0,start,0)?;
    for _ in 0..initial{q=dir.offset(q)?;place_log(tx,r,tree,q,Some(dir),logs)?;}
    let vertical=if end.y>q.y{Face::Up}else{Face::Down};
    while q!=end{
        let distance=manhattan(q,end);
        if distance>128{return Err(FeatureError::Capacity("cherry branch path"));}
        let dy=(i64::from(end.y)-i64::from(q.y)).abs() as f32;
        let move_vertically=r.next_float()<dy/distance as f32;
        q=if move_vertically{vertical.offset(q)?}else{dir.offset(q)?};
        place_log(tx,r,tree,q,if move_vertically{None}else{Some(dir)},logs)?;
    }
    Ok(FoliageAttachment::new(end.offset(0,1,0)?,0,false))
}
#[derive(Clone,Copy)]
struct FoliageRow{a:FoliageAttachment,center:Pos,radius:i32,y:i32}
impl FoliageRow{
    fn new(a:FoliageAttachment,center:Pos,radius:i32,y:i32)->Self{Self{a,center,radius,y}}
}
fn cherry_row(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,tree:&Value,cfg:&Value,
    row:FoliageRow,leaves:&mut BTreeSet<Pos>)->FeatureResult<()>{
    let FoliageRow{a,center,radius,y}=row;
    if radius<0{return Ok(());}
    if radius>64{return Err(FeatureError::Capacity("cherry leaf radius"));}
    let wide=probability(get(cfg,"wide_bottom_layer_hole_chance")?)?;
    let corner_chance=probability(get(cfg,"corner_hole_chance")?)?;
    let d=i32::from(a.double);
    for dx in -radius..=radius+d{for dz in -radius..=radius+d{
        let x=if a.double{dx.abs().min((dx-1).abs())}else{dx.abs()};
        let z=if a.double{dz.abs().min((dz-1).abs())}else{dz.abs()};
        if y== -1&&(x==radius||z==radius)&&r.next_float()<wide{continue;}
        let corner=x==radius&&z==radius;
        let skip=if radius>2{corner||(x+z>2*radius-2&&r.next_float()<corner_chance)}
            else{corner&&r.next_float()<corner_chance};
        if !skip{try_leaf(tx,r,tree,center.offset(dx,y,dz)?,leaves)?;}
    }}Ok(())
}
fn cherry_hanging_row(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,tree:&Value,cfg:&Value,
    row:FoliageRow,leaves:&mut BTreeSet<Pos>)->FeatureResult<()>{
    cherry_row(tx,r,tree,cfg,row,leaves)?;
    let FoliageRow{a,center,radius,y}=row;
    if radius<0{return Ok(());}
    let hanging=probability(get(cfg,"hanging_leaves_chance")?)?;
    let extension=probability(get(cfg,"hanging_leaves_extension_chance")?)?;
    let reference=Face::Down.offset(center)?;let d=i32::from(a.double);
    for (i,dir) in HORIZONTAL.into_iter().enumerate(){
        let clockwise=HORIZONTAL[(i+1)%4];
        let extent=if matches!(clockwise,Face::East|Face::South){radius+d}else{radius};
        let mut q=face_step(face_step(center.offset(0,y-1,0)?,clockwise,extent)?,dir,-radius)?;
        for _ in -radius..radius+d{
            let above=Face::Up.offset(q)?;
            if leaves.contains(&above)&&manhattan(q,reference)<7&&r.next_float()<=hanging&&try_leaf(tx,r,tree,q,leaves)?{
                let below=Face::Down.offset(q)?;
                if manhattan(below,reference)<7&&r.next_float()<=extension{try_leaf(tx,r,tree,below,leaves)?;}
            }
            q=dir.offset(q)?;
        }
    }Ok(())
}


/// Actual subtype override used by TrunkPlacer.validTreePos and isFree.
/// Mangrove's registered holder set is checked against the real staged
/// block state, never against broad collision or material heuristics.
fn trunk_valid_pos(tx:&FeatureTxn<'_, '_>,tree:&Value,id:u32)->FeatureResult<bool>{
    if tx.data.tree_replaceable(id)?{return Ok(true);}
    let cfg=get(tree,"trunk_placer")?;
    if string(get(cfg,"type")?)?=="minecraft:upwards_branching_trunk_placer"{
        return holder_matches(tx.data,id,get(cfg,"can_grow_through")?);
    }
    Ok(false)
}
fn fancy_limb(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,tree:&Value,from:Pos,to:Pos,
    place:bool,logs:&mut BTreeSet<Pos>)->FeatureResult<bool>{
    if !place&&from==to{return Ok(true)}
    let delta=[to.x.checked_sub(from.x).ok_or_else(||invalid("limb x overflow"))?,
        to.y.checked_sub(from.y).ok_or_else(||invalid("limb y overflow"))?,
        to.z.checked_sub(from.z).ok_or_else(||invalid("limb z overflow"))?];
    let steps=delta.iter().map(|v|v.unsigned_abs()).max().ok_or_else(||invalid("limb axes"))?;
    if steps>256{return Err(FeatureError::Capacity("fancy limb length"))}
    let stride=delta.map(|v|v as f32/steps as f32);
    for i in 0..=steps{
        // Java Mth.floor(float) after 0.5f + i*stride. Java's floor(NaN)
        // narrows to zero for the degenerate placement-only limb.
        let d=stride.map(|v|(0.5+i as f32*v).floor() as i32);
        let q=from.offset(d[0],d[1],d[2])?;
        if place{
            let x=d[0].unsigned_abs();let z=d[2].unsigned_abs();
            let axis=if x.max(z)==0{Face::Up}else if x>=z{Face::East}else{Face::South};
            place_log(tx,r,tree,q,Some(axis),logs)?;
        }else{
            if !tx.region.in_height(q){return Ok(false)}
            let id=tx.read(q)?;
            if !trunk_valid_pos(tx,tree,id)?&&!tx.data.in_tag(id,"minecraft:logs")?{return Ok(false)}
        }
    }
    Ok(true)
}
fn fancy_tree_shape(height:i32,layer:i32)->f32{
    if (layer as f32)<height as f32*0.3{return -1.0}
    let half=height as f32/2.0;let d=half-layer as f32;
    if d==0.0{return half*0.5}
    if d.abs()>=half{return 0.0}
    (half*half-d*d).sqrt()*0.5
}
fn fancy_trunk(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,tree:&Value,p:Pos,h:i32,
    logs:&mut BTreeSet<Pos>)->FeatureResult<Vec<FoliageAttachment>>{
    let total=h+2;let trunk_height=(f64::from(total)*0.618).floor() as i32;
    place_soil(tx,r,tree,p.offset(0,-1,0)?)?;
    let clusters=1.min((1.382+(f64::from(total)/13.0).powf(2.0)).floor() as i32);
    let trunk_top=p.offset(0,trunk_height,0)?.y;
    let start=total-5;
    let mut foliage=vec![(p.offset(0,start,0)?,trunk_top)];
    for layer in (0..=start).rev(){
        let shape=fancy_tree_shape(total,layer);if shape<0.0{continue}
        for _ in 0..clusters{
            let radius=f64::from(shape)*(f64::from(r.next_float())+0.328);
            let angle=f64::from(r.next_float()*2.0)*std::f64::consts::PI;
            let dx=(radius*angle.sin()+0.5).floor() as i32;
            let dz=(radius*angle.cos()+0.5).floor() as i32;
            let candidate=p.offset(dx,layer-1,dz)?;
            if !fancy_limb(tx,r,tree,candidate,candidate.offset(0,5,0)?,false,logs)?{continue}
            let projected=f64::from(candidate.y)-(f64::from(dx)*f64::from(dx)+f64::from(dz)*f64::from(dz)).sqrt()*0.381;
            let y=if projected>f64::from(trunk_top){trunk_top}else{projected as i32};
            let branch=Pos::new(p.x,y,p.z);
            if fancy_limb(tx,r,tree,branch,candidate,false,logs)?{foliage.push((candidate,y))}
        }
    }
    fancy_limb(tx,r,tree,p,p.offset(0,trunk_height,0)?,true,logs)?;
    for &(at,y) in &foliage{
        let branch=Pos::new(p.x,y,p.z);
        if branch!=at&&f64::from(y-p.y)>=f64::from(total)*0.2{fancy_limb(tx,r,tree,branch,at,true,logs)?;}
    }
    Ok(foliage.into_iter().filter(|(_,y)|f64::from(*y-p.y)>=f64::from(total)*0.2)
        .map(|(at,_)|FoliageAttachment::new(at,0,false)).collect())
}
fn upwards_trunk(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,tree:&Value,p:Pos,h:i32,
    logs:&mut BTreeSet<Pos>)->FeatureResult<Vec<FoliageAttachment>>{
    let cfg=get(tree,"trunk_placer")?;
    let chance=probability(get(cfg,"place_branch_per_log_probability")?)?;
    let mut out=Vec::new();
    // This subtype does NOT call placeBelowTrunkBlock. In a full mangrove
    // tree the separately configured root placer must have run first.
    for level in 0..h{
        let log=p.offset(0,level,0)?;
        if place_log(tx,r,tree,log,None,logs)?&&level<h-1&&r.next_float()<chance{
            let dir=HORIZONTAL[r.next_int(4)? as usize];
            let length=sample_int(r,get(cfg,"extra_branch_length")?,0)?;
            let second=sample_int(r,get(cfg,"extra_branch_length")?,0)?;
            if !(0..=128).contains(&length)||!(0..=128).contains(&second){return Err(FeatureError::Capacity("upwards trunk length"))}
            let start=(length-second-1).max(0);
            let mut steps=sample_int(r,get(cfg,"extra_branch_steps")?,0)?;
            if !(1..=128).contains(&steps){return Err(FeatureError::Capacity("upwards trunk steps"))}
            let mut horizontal=log;
            let mut top=log.offset(0,start,0)?.y;
            for offset in start..h{
                if steps<=0{break}
                if offset>=1{
                    horizontal=dir.offset(horizontal)?;
                    let q=Pos::new(horizontal.x,log.offset(0,offset,0)?.y,horizontal.z);
                    top=q.y;
                    if place_log(tx,r,tree,q,None,logs)?{top=q.offset(0,1,0)?.y;}
                    out.push(FoliageAttachment::new(q,0,false));
                }
                steps-=1;
            }
            if top-log.y>1{
                let q=Pos::new(horizontal.x,top,horizontal.z);
                out.push(FoliageAttachment::new(q,0,false));
                out.push(FoliageAttachment::new(q.offset(0,-2,0)?,0,false));
            }
        }
        if level==h-1{out.push(FoliageAttachment::new(log.offset(0,1,0)?,0,false))}
    }
    Ok(out)
}

fn place_trunk_family(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,tree:&Value,p:Pos,h:i32,
    logs:&mut BTreeSet<Pos>)->FeatureResult<Vec<FoliageAttachment>>{
    let cfg=get(tree,"trunk_placer")?;
    match string(get(cfg,"type")?)?{
        "minecraft:straight_trunk_placer"=>{
            place_soil(tx,r,tree,p.offset(0,-1,0)?)?;
            for y in 0..h{place_log(tx,r,tree,p.offset(0,y,0)?,None,logs)?;}
            Ok(vec![FoliageAttachment::new(p.offset(0,h,0)?,0,false)])
        }
        "minecraft:giant_trunk_placer"=>giant_trunk(tx,r,tree,p,h,logs),
        "minecraft:fancy_trunk_placer"=>fancy_trunk(tx,r,tree,p,h,logs),
        "minecraft:upwards_branching_trunk_placer"=>upwards_trunk(tx,r,tree,p,h,logs),
        "minecraft:forking_trunk_placer"=>{
            place_soil(tx,r,tree,p.offset(0,-1,0)?)?;
            let dir=HORIZONTAL[r.next_int(4)? as usize];
            let bend=h-r.next_int(4)?-1;
            let mut steps=3-r.next_int(3)?;
            let mut horizontal=p;let mut top=None;let mut out=Vec::new();
            for y in 0..h{
                if y>=bend&&steps>0{horizontal=dir.offset(horizontal)?;steps-=1;}
                let q=Pos::new(horizontal.x,p.y+y,horizontal.z);
                if place_log(tx,r,tree,q,None,logs)?{top=Some(q.y+1);}
            }
            if let Some(y)=top{out.push(FoliageAttachment::new(Pos::new(horizontal.x,y,horizontal.z),1,false));}
            let branch_dir=HORIZONTAL[r.next_int(4)? as usize];
            if branch_dir!=dir{
                let mut y=bend-r.next_int(2)?-1;let mut length=1+r.next_int(3)?;
                let mut horizontal=p;let mut top=None;
                while y<h&&length>0{
                    if y>=1{
                        horizontal=branch_dir.offset(horizontal)?;
                        let q=Pos::new(horizontal.x,p.y+y,horizontal.z);
                        if place_log(tx,r,tree,q,None,logs)?{top=Some(q.y+1);}
                    }
                    y+=1;length-=1;
                }
                if let Some(y)=top{out.push(FoliageAttachment::new(Pos::new(horizontal.x,y,horizontal.z),0,false));}
            }
            Ok(out)
        }
        "minecraft:dark_oak_trunk_placer"=>{
            for(x,z)in [(0,0),(1,0),(0,1),(1,1)]{place_soil(tx,r,tree,p.offset(x,-1,z)?)?;}
            let dir=HORIZONTAL[r.next_int(4)? as usize];
            let bend=h-r.next_int(4)?;let mut steps=2-r.next_int(3)?;
            let mut horizontal=p;let top=p.y+h-1;
            for y in 0..h{
                if y>=bend&&steps>0{horizontal=dir.offset(horizontal)?;steps-=1;}
                let q=Pos::new(horizontal.x,p.y+y,horizontal.z);let old=tx.read(q)?;
                if tx.data.air(old)?||tx.data.in_tag(old,"minecraft:leaves")?{
                    for(x,z)in [(0,0),(1,0),(0,1),(1,1)]{place_log(tx,r,tree,q.offset(x,0,z)?,None,logs)?;}
                }
            }
            let mut out=vec![FoliageAttachment::new(Pos::new(horizontal.x,top,horizontal.z),0,true)];
            for dx in -1..=2{for dz in -1..=2{
                if (0..=1).contains(&dx)&&(0..=1).contains(&dz){continue;}
                if r.next_int(3)?>0{continue;}
                let len=2+r.next_int(3)?;
                for y in 0..len{place_log(tx,r,tree,p.offset(dx,top-p.y-y-1,dz)?,None,logs)?;}
                out.push(FoliageAttachment::new(p.offset(dx,top-p.y,dz)?,0,false));
            }}Ok(out)
        }
        "minecraft:bending_trunk_placer"=>{
            let dir=HORIZONTAL[r.next_int(4)? as usize];let last=h-1;
            place_soil(tx,r,tree,p.offset(0,-1,0)?)?;
            let minimum=int(get(cfg,"min_height_for_leaves")?)?;
            let mut q=p;let mut out=Vec::new();
            for i in 0..=last{
                if i+1>=last+r.next_int(2)?{q=dir.offset(q)?;}
                place_log(tx,r,tree,q,None,logs)?;
                if i>=minimum{out.push(FoliageAttachment::new(q,0,false));}
                q=Face::Up.offset(q)?;
            }
            let length=sample_int(r,get(cfg,"bend_length")?,0)?;
            if !(0..=64).contains(&length){return Err(invalid("bend length bound"));}
            for _ in 0..=length{
                place_log(tx,r,tree,q,None,logs)?;
                out.push(FoliageAttachment::new(q,0,false));q=dir.offset(q)?;
            }Ok(out)
        }
        "minecraft:poplar_trunk_placer"=>{
            place_soil(tx,r,tree,p.offset(0,-1,0)?)?;
            let branch_level=h-sample_int(r,get(cfg,"trunk_height_above_branches")?,0)?;
            for y in 0..h{
                let q=p.offset(0,y,0)?;place_log(tx,r,tree,q,None,logs)?;
                // Direction.allShuffled shuffles all SIX values with five
                // draws, THEN filters vertical directions, every trunk layer.
                let mut directions=SIX;
                for n in (2..=directions.len()).rev(){directions.swap(n-1,r.next_int(n as i32)? as usize);}
                if y==branch_level-1{
                    let count=sample_int(r,get(cfg,"branch_amount")?,0)?;
                    if !(0..=4).contains(&count){return Err(invalid("poplar branch count"));}
                    for dir in directions.into_iter().filter(|d|!matches!(d,Face::Up|Face::Down)).take(count as usize){
                        place_log(tx,r,tree,dir.offset(q)?,Some(dir),logs)?;
                    }
                }
            }Ok(vec![FoliageAttachment::new(p.offset(0,branch_level,0)?,0,false)])
        }
        "minecraft:mega_jungle_trunk_placer"=>{
            let mut out=giant_trunk(tx,r,tree,p,h,logs)?;
            let mut y=h-2-r.next_int(4)?;
            while y>h/2{
                let angle=r.next_float()*std::f32::consts::TAU;
                let cosine=feature_trig(angle,true);let sine=feature_trig(angle,false);
                let mut x=0;let mut z=0;
                for i in 0..5{
                    x=(1.5+cosine*i as f32) as i32;z=(1.5+sine*i as f32) as i32;
                    place_log(tx,r,tree,p.offset(x,y-3+i/2,z)?,None,logs)?;
                }
                out.push(FoliageAttachment::new(p.offset(x,y,z)?,-2,false));
                y-=2+r.next_int(4)?;
            }Ok(out)
        }
        "minecraft:cherry_trunk_placer"=>{
            place_soil(tx,r,tree,p.offset(0,-1,0)?)?;
            let start=get(cfg,"branch_start_offset_from_top")?;
            let min=int(get(start,"min_inclusive")?)?;let max=int(get(start,"max_inclusive")?)?;
            let first=(h-1+inclusive(r,min,max)?).max(0);
            let mut second=(h-1+inclusive(r,min,max-1)?).max(0);
            if second>=first{second+=1;}
            let count=sample_int(r,get(cfg,"branch_count")?,0)?;
            if !(1..=3).contains(&count){return Err(invalid("cherry branch count"));}
            let trunk_height=if count==3{h}else if count>=2{first.max(second)+1}else{first+1};
            for y in 0..trunk_height{place_log(tx,r,tree,p.offset(0,y,0)?,None,logs)?;}
            let mut out=Vec::new();
            if count==3{out.push(FoliageAttachment::new(p.offset(0,trunk_height,0)?,0,false));}
            let dir=HORIZONTAL[r.next_int(4)? as usize];
            out.push(cherry_branch(tx,r,tree,cfg,CherryBranchParams{p,h,dir,start:first,above_trunk:first<trunk_height-1},logs)?);
            if count>=2{out.push(cherry_branch(tx,r,tree,cfg,CherryBranchParams{p,h,dir:dir.opposite(),start:second,above_trunk:second<trunk_height-1},logs)?);}
            Ok(out)
        }

        ty=>Err(missing(format!("trunk placer {ty}"))),
    }
}
fn try_leaf(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,tree:&Value,p:Pos,leaves:&mut BTreeSet<Pos>)->FeatureResult<bool>{
    if !tx.region.in_height(p){return Ok(false);}
    let old=tx.read(p)?;
    if !tx.data.tree_replaceable(old)?||tx.data.state(old)?.properties.get("persistent").is_some_and(|v|v=="true"){return Ok(false);}
    let id=sample_state(tx,r,get(tree,"foliage_provider")?,p,0)?.ok_or_else(||invalid("foliage provider yielded no state"))?;
    if !tx.data.in_tag(id,"minecraft:leaves")?{return Err(missing("non-leaf foliage state"));}
    let id=tx.data.property(id,"persistent","false")?;
    let id=tx.data.property(id,"distance","7")?;
    let id=if tx.data.state(id)?.properties.contains_key("waterlogged"){tx.data.property(id,"waterlogged",if water_source(tx.data,old)?{"true"}else{"false"})?}else{id};
    tx.write(p,id)?;leaves.insert(p);Ok(true)
}
fn foliage_height(r:&mut FeatureRandom,cfg:&Value,h:i32)->FeatureResult<i32>{
    match string(get(cfg,"type")?)?{
        "minecraft:blob_foliage_placer"|"minecraft:bush_foliage_placer"|"minecraft:jungle_foliage_placer"|"minecraft:fancy_foliage_placer"=>int(get(cfg,"height")?),
        "minecraft:acacia_foliage_placer"=>Ok(0),
        "minecraft:dark_oak_foliage_placer"=>Ok(4),
        "minecraft:spruce_foliage_placer"=>Ok(4.max(h-sample_int(r,get(cfg,"trunk_height")?,0)?)),
        "minecraft:pine_foliage_placer"|"minecraft:poplar_foliage_placer"|"minecraft:cherry_foliage_placer"=>sample_int(r,get(cfg,"height")?,0),
        "minecraft:mega_pine_foliage_placer"=>sample_int(r,get(cfg,"crown_height")?,0),
        "minecraft:random_spread_foliage_placer"=>sample_int(r,get(cfg,"foliage_height")?,0),
        ty=>Err(missing(format!("foliage placer {ty}"))),
    }
}
fn foliage_radius(r:&mut FeatureRandom,cfg:&Value,trunk_below:i32)->FeatureResult<i32>{
    let n=sample_int(r,get(cfg,"radius")?,0)?;
    if string(get(cfg,"type")?)?=="minecraft:pine_foliage_placer"{Ok(n+r.next_int((trunk_below+1).max(1))?)}else{Ok(n)}
}
fn base_skip(r:&mut FeatureRandom,kind:&str,dx:i32,y:i32,dz:i32,radius:i32,double:bool)->FeatureResult<bool>{
    // The base method normalizes signed coordinates against a 1x1 or
    // 2x2 trunk. Dark oak overrides an additional signed corner condition.
    if kind=="minecraft:dark_oak_foliage_placer"&&y==0&&double&&(dx== -radius||dx>=radius)&&(dz== -radius||dz>=radius){return Ok(true);}
    let x=if double{dx.abs().min((dx-1).abs())}else{dx.abs()};
    let z=if double{dz.abs().min((dz-1).abs())}else{dz.abs()};
    let corner=x==radius&&z==radius;
    match kind{
        "minecraft:blob_foliage_placer"=>Ok(corner&&(r.next_int(2)?==0||y==0)),
        "minecraft:bush_foliage_placer"=>Ok(corner&&r.next_int(2)?==0),
        "minecraft:acacia_foliage_placer"=>Ok(if y==0{(x>1||z>1)&&x!=0&&z!=0}else{corner&&radius>0}),
        "minecraft:spruce_foliage_placer"|"minecraft:pine_foliage_placer"=>Ok(corner&&radius>0),
        "minecraft:mega_pine_foliage_placer"|"minecraft:jungle_foliage_placer"=>Ok(x+z>=7||x*x+z*z>radius*radius),
        "minecraft:fancy_foliage_placer"=>Ok((x as f32+0.5)*(x as f32+0.5)+(z as f32+0.5)*(z as f32+0.5)> (radius*radius) as f32),
        "minecraft:dark_oak_foliage_placer"=>Ok(if y== -1&&!double{corner}else if y==1{x+z>radius*2-2}else{false}),
        ty=>Err(missing(format!("foliage row predicate {ty}"))),
    }
}
fn leaf_row(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,tree:&Value,kind:&str,
    row:FoliageRow,leaves:&mut BTreeSet<Pos>)->FeatureResult<()>{
    let FoliageRow{a,center,radius,y}=row;
    if radius<0{return Ok(());}
    if radius>64{return Err(FeatureError::Capacity("foliage radius"));}
    let d=i32::from(a.double);
    for dx in -radius..=radius+d{for dz in -radius..=radius+d{
        if !base_skip(r,kind,dx,y,dz,radius,a.double)?{try_leaf(tx,r,tree,center.offset(dx,y,dz)?,leaves)?;}
    }}
    Ok(())
}
fn poplar_corner_cut(dx:i32,dz:i32,radius:i32,partial:bool,flip:bool)->i32{
    let chosen=if flip{(dx>0&&dz>0)||(dx<0&&dz<0)}else{(dx>0&&dz<0)||(dx<0&&dz>0)};
    if chosen{radius-1}else if partial{radius+1}else{radius}
}
#[derive(Clone,Copy)]
struct PoplarGeometry{row:FoliageRow,height:i32,flip:bool}
fn poplar_row(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,tree:&Value,
    geometry:PoplarGeometry,chance:f32,leaves:&mut BTreeSet<Pos>)->FeatureResult<()>{
    let PoplarGeometry{row,height,flip}=geometry;
    let FoliageRow{a,center,radius,y}=row;
    if radius<0{return Ok(());}
    if radius>64{return Err(FeatureError::Capacity("poplar radius"));}
    let d=i32::from(a.double);let partial=y==height-1||y==height-2;
    for dx in -radius..=radius+d{for dz in -radius..=radius+d{
        let x=dx.abs();let z=dz.abs();
        let cut=poplar_corner_cut(dx,dz,radius,partial,flip);
        if partial&&(x==radius||z==radius){continue;}
        let hole=i32::from(r.next_float()<=chance);
        if x+z<=2*radius-cut-hole{try_leaf(tx,r,tree,center.offset(dx,y,dz)?,leaves)?;}
    }}Ok(())
}
fn poplar_replace_logs(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,tree:&Value,
    geometry:PoplarGeometry,logs:&mut BTreeSet<Pos>,leaves:&mut BTreeSet<Pos>)->FeatureResult<()>{
    let PoplarGeometry{row,height,flip}=geometry;
    let FoliageRow{a,center,radius,y}=row;
    let d=i32::from(a.double);let partial=y==height-1||y==height-2;
    for dx in -radius..=radius+d{for dz in -radius..=radius+d{
        let x=dx.abs();let z=dz.abs();
        let cut=poplar_corner_cut(dx,dz,radius,partial,flip);
        if x+z>2*radius-cut-2||!((z==0&&radius-x>=4)||(x==0&&radius-z>=4)){continue;}
        let q=center.offset(dx,y,dz)?;
        let expected=sample_state(tx,r,get(tree,"foliage_provider")?,q,0)?.ok_or_else(||invalid("poplar foliage provider yielded no state"))?;
        // The official tryPlaceLog compares current state to a fresh foliage
        // provider draw. It does not replace arbitrary nearby trees.
        if tx.read(q)?!=expected{continue;}
        let id=sample_state(tx,r,get(tree,"trunk_provider")?,q,0)?.ok_or_else(||invalid("poplar trunk provider yielded no state"))?;
        let id=tx.data.property(id,"axis",if z==0{"x"}else{"z"})?;
        if !tx.data.in_tag(id,"minecraft:logs")?{return Err(missing("poplar non-log provider"));}
        tx.write(q,id)?;logs.insert(q);
        // FoliageSetter tracks this position even when its new state is log.
        leaves.insert(q);
    }}Ok(())
}
struct FoliageDimensions{foliage_height:i32,radius:i32}
fn place_foliage_family(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,tree:&Value,a:FoliageAttachment,
    dimensions:FoliageDimensions,logs:&mut BTreeSet<Pos>,leaves:&mut BTreeSet<Pos>)->FeatureResult<()>{
    let FoliageDimensions{foliage_height,radius}=dimensions;
    let cfg=get(tree,"foliage_placer")?;let kind=string(get(cfg,"type")?)?;
    let offset=sample_int(r,get(cfg,"offset")?,0)?;
    let h=foliage_height+a.height;let rad=radius+a.radius;
    if !(-32..=32).contains(&offset)||!(0..=96).contains(&h)||!(-16..=64).contains(&rad){return Err(invalid("foliage attachment bounds"));}
    match kind{
        "minecraft:blob_foliage_placer"|"minecraft:bush_foliage_placer"=>{
            for y in (offset-h..=offset).rev(){
                let row=if kind=="minecraft:blob_foliage_placer"{(rad-1-y/2).max(0)}else{rad-1-y};
                leaf_row(tx,r,tree,kind,FoliageRow::new(a,a.pos,row,y),leaves)?;
            }
        }
        "minecraft:acacia_foliage_placer"=>{
            let center=a.pos.offset(0,offset,0)?;
            leaf_row(tx,r,tree,kind,FoliageRow::new(a,center,rad,-1-h),leaves)?;
            leaf_row(tx,r,tree,kind,FoliageRow::new(a,center,radius-1,-h),leaves)?;
            leaf_row(tx,r,tree,kind,FoliageRow::new(a,center,rad-1,0),leaves)?;
        }
        "minecraft:spruce_foliage_placer"=>{
            let mut row=r.next_int(2)?;let mut target=1;let mut previous=0;
            for y in (-h..=offset).rev(){
                leaf_row(tx,r,tree,kind,FoliageRow::new(a,a.pos,row,y),leaves)?;
                if row>=target{row=previous;previous=1;target=(target+1).min(rad);}else{row+=1;}
            }
        }
        "minecraft:pine_foliage_placer"=>{
            let mut row=0;
            for y in (offset-h..=offset).rev(){
                leaf_row(tx,r,tree,kind,FoliageRow::new(a,a.pos,row,y),leaves)?;
                if row>=1&&y==offset-h+1{row-=1;}else if row<rad{row+=1;}
            }
        }
        "minecraft:mega_pine_foliage_placer"=>{
            if h==0{return Err(invalid("zero mega pine crown"));}
            let mut previous=0;
            for dy in offset-h..=offset{
                let raw=rad+(((-dy) as f32/h as f32)*3.5).floor() as i32;
                let center=a.pos.offset(0,dy,0)?;
                let row=if -dy>0&&raw==previous&&center.y&1==0{raw+1}else{raw};
                leaf_row(tx,r,tree,kind,FoliageRow::new(a,center,row,0),leaves)?;previous=raw;
            }
        }
        "minecraft:dark_oak_foliage_placer"=>{
            let center=a.pos.offset(0,offset,0)?;
            if a.double{
                leaf_row(tx,r,tree,kind,FoliageRow::new(a,center,radius+2,-1),leaves)?;
                leaf_row(tx,r,tree,kind,FoliageRow::new(a,center,radius+3,0),leaves)?;
                leaf_row(tx,r,tree,kind,FoliageRow::new(a,center,radius+2,1),leaves)?;
                if r.bits(1)!=0{leaf_row(tx,r,tree,kind,FoliageRow::new(a,center,radius,2),leaves)?;}
            }else{
                leaf_row(tx,r,tree,kind,FoliageRow::new(a,center,radius+2,-1),leaves)?;
                leaf_row(tx,r,tree,kind,FoliageRow::new(a,center,radius+1,0),leaves)?;
            }
        }
        "minecraft:random_spread_foliage_placer"=>{
            let attempts=int(get(cfg,"leaf_placement_attempts")?)?;
            if !(0..=4096).contains(&attempts)||radius<=0||foliage_height<=0{return Err(invalid("random spread foliage bounds"));}
            for _ in 0..attempts{
                let dx=r.next_int(radius)?-r.next_int(radius)?;
                let dy=r.next_int(foliage_height)?-r.next_int(foliage_height)?;
                let dz=r.next_int(radius)?-r.next_int(radius)?;
                try_leaf(tx,r,tree,a.pos.offset(dx,dy,dz)?,leaves)?;
            }
        }
        "minecraft:poplar_foliage_placer"=>{
            let center=a.pos.offset(0,offset,0)?;let radius=rad-1;let flip=r.bits(1)!=0;
            let chance=probability(get(cfg,"side_hole_chance")?)?;
            poplar_row(tx,r,tree,PoplarGeometry{row:FoliageRow::new(a,center,radius-2,h-1),height:h,flip},chance,leaves)?;
            poplar_row(tx,r,tree,PoplarGeometry{row:FoliageRow::new(a,center,radius-1,h-2),height:h,flip},chance,leaves)?;
            poplar_row(tx,r,tree,PoplarGeometry{row:FoliageRow::new(a,center,radius-1,h-3),height:h,flip},chance,leaves)?;
            for y in (1..=h-4).rev(){poplar_row(tx,r,tree,PoplarGeometry{row:FoliageRow::new(a,center,radius,y),height:h,flip},chance,leaves)?;}
            poplar_replace_logs(tx,r,tree,PoplarGeometry{row:FoliageRow::new(a,center,radius,h-4),height:h,flip},logs,leaves)?;
            poplar_row(tx,r,tree,PoplarGeometry{row:FoliageRow::new(a,center,radius-1,0),height:h,flip},chance,leaves)?;
            poplar_row(tx,r,tree,PoplarGeometry{row:FoliageRow::new(a,center,(radius-2).clamp(1,2),-1),height:h,flip},chance,leaves)?;
        }
        "minecraft:jungle_foliage_placer"=>{
            let depth=if a.double{foliage_height}else{1+r.next_int(2)?}+a.height;
            for y in (offset-depth..=offset).rev(){leaf_row(tx,r,tree,kind,FoliageRow::new(a,a.pos,rad+1-y,y),leaves)?;}
        }
        "minecraft:fancy_foliage_placer"=>{
            for y in (offset-foliage_height..=offset).rev(){
                let row=radius+i32::from(y!=offset&&y!=offset-foliage_height);
                leaf_row(tx,r,tree,kind,FoliageRow::new(a,a.pos,row,y),leaves)?;
            }
        }
        "minecraft:cherry_foliage_placer"=>{
            let center=a.pos.offset(0,offset,0)?;let rad=rad-1;
            cherry_row(tx,r,tree,cfg,FoliageRow::new(a,center,rad-2,h-3),leaves)?;
            cherry_row(tx,r,tree,cfg,FoliageRow::new(a,center,rad-1,h-4),leaves)?;
            for y in (0..=h-5).rev(){cherry_row(tx,r,tree,cfg,FoliageRow::new(a,center,rad,y),leaves)?;}
            cherry_hanging_row(tx,r,tree,cfg,FoliageRow::new(a,center,rad,-1),leaves)?;
            cherry_hanging_row(tx,r,tree,cfg,FoliageRow::new(a,center,rad-1,-2),leaves)?;
        }

        ty=>return Err(missing(format!("foliage placer {ty}"))),
    }
    Ok(())
}
/// Actual selected trunk/foliage algorithms, sampled independently from
/// loaded 26.3 configuration. Arbitrary root placers and unported branches
/// remain errors, not generic substitute shapes.
fn tree_feature(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,v:&Value,origin:Pos)->FeatureResult<bool>{
    let trunk=get(v,"trunk_placer")?;let foliage=get(v,"foliage_placer")?;let size=get(v,"minimum_size")?;
    if v.get("root_placer").is_some(){return Err(missing("root placer")); }
    let s=string(get(size,"type")?)?;
    if !matches!(s,"minecraft:two_layers_feature_size"|"minecraft:three_layers_feature_size"){return Err(missing(format!("feature size {s}")));}
    let base=int(get(trunk,"base_height")?)?;let a=int(get(trunk,"height_rand_a")?)?;let b=int(get(trunk,"height_rand_b")?)?;
    if !(0..=32).contains(&a)||!(0..=32).contains(&b)||!(0..=32).contains(&base){return Err(invalid("trunk codec bounds"));}
    let height=base+r.next_int(a+1)?+r.next_int(b+1)?;
    let foliage_height=foliage_height(r,foliage,height)?;
    let radius=foliage_radius(r,foliage,height-foliage_height)?;
    let limit=int_field(size,"limit",1)?;let lower=int_field(size,"lower_size",0)?;let upper=int_field(size,"upper_size",1)?;
    let upper_limit=int_field(size,"upper_limit",1)?;let middle=int_field(size,"middle_size",1)?;
    if !(0..=64).contains(&radius)||!(0..=96).contains(&foliage_height)||!(0..=81).contains(&limit)||
        !(0..=81).contains(&upper_limit)||!(0..=16).contains(&lower)||!(0..=16).contains(&middle)||!(0..=16).contains(&upper){return Err(invalid("tree size bound"));}
    if origin.y<tx.region.build_height.start+1||origin.y.checked_add(height+1).is_none_or(|y|y>tx.region.build_height.end){return Ok(false);}
    let ignore_vines=bool_field(v,"ignore_vines",false)?;let mut free_height=height;
    'clearance:for dy in 0..=height+1{
        let reach=if dy<limit{lower}else if s=="minecraft:three_layers_feature_size"&&dy<height-upper_limit{middle}else{upper};
        for dx in -reach..=reach{for dz in -reach..=reach{
            let p=origin.offset(dx,dy,dz)?;
            if !tx.region.in_height(p){free_height=dy-2;break 'clearance;}
            let id=tx.read(p)?;
            let is_free=trunk_valid_pos(tx,v,id)?||tx.data.in_tag(id,"minecraft:logs")?;
            if !is_free||(!ignore_vines&&tx.data.state(id)?.name=="minecraft:vine"){free_height=dy-2;break 'clearance;}
        }}
    }
    if free_height<height&&size.get("min_clipped_height").map(int).transpose()?.is_none_or(|min|free_height<min){return Ok(false);}
    if free_height<=0{return Ok(false);}
    let mut logs=BTreeSet::new();let mut leaves=BTreeSet::new();
    let attachments=place_trunk_family(tx,r,v,origin,free_height,&mut logs)?;
    for a in attachments{place_foliage_family(tx,r,v,a,FoliageDimensions{foliage_height,radius},&mut logs,&mut leaves)?;}
    if logs.is_empty()&&leaves.is_empty(){return Ok(false);}
    tree_decorators(tx,r,array(get(v,"decorators")?)?,&logs,&leaves)?;
    // Poplar's foliage setter also tracks logs placed through the leaf row
    // path; actual final states determine BFS leaf vertices.
    let mut actual_leaves=BTreeSet::new();
    for p in leaves{if tx.data.in_tag(tx.read(p)?,"minecraft:leaves")?{actual_leaves.insert(p);}}
    update_leaf_distance(tx,&logs,&actual_leaves)?;
    Ok(true)
}

fn disk(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,v:&Value,p:Pos)->FeatureResult<bool>{
    let half=int(get(v,"half_height")?)?;
    let radius=sample_int(r,get(v,"radius")?,0)?;
    if !(0..=16).contains(&half)||!(0..=64).contains(&radius){return Err(invalid("disk bound"));}
    let mut placed=false;
    // BlockPos.betweenClosed iterates X first, then Y, then Z;
    // the horizontal disk therefore scans Z outer / X inner.
    for dz in -radius..=radius{for dx in -radius..=radius{
        if dx*dx+dz*dz>radius*radius{continue;}
        let mut in_column=false;
        for dy in (-half..=half).rev(){
            let q=p.offset(dx,dy,dz)?;
            if !tx.region.in_height(q){continue;}
            if predicate(tx,get(v,"target")?,q,0)?{
                if let Some(id)=sample_state(tx,r,get(v,"state_provider")?,q,0)?{
                    tx.write(q,id)?;
                    if !in_column{
                        let mut above=q;
                        for _ in 0..2{above=Face::Up.offset(above)?;
                            if !tx.region.in_height(above)||tx.data.air(tx.read(above)?)?{break;}
                            tx.mark_postprocess(above)?;
                        }
                    }
                    in_column=true;placed=true;
                }
            }else{in_column=false;}
        }
    }}
    Ok(placed)
}
fn ore_target(tx:&FeatureTxn<'_, '_>,r:&mut FeatureRandom,v:&Value,id:u32)->FeatureResult<bool>{
    match string(get(v,"predicate_type")?)?{
        "minecraft:tag_match"=>tx.data.in_tag(id,string(get(v,"tag")?)?),
        "minecraft:block_match"=>Ok(tx.data.state(id)?.name==string(get(v,"block")?)?),
        "minecraft:blockstate_match"=>Ok(id==tx.data.state_spec(get(v,"block_state")?)?),
        "minecraft:random_block_match"=>Ok(tx.data.state(id)?.name==string(get(v,"block")?)?&&r.next_float()<probability(get(v,"probability")?)?),
        ty=>Err(missing(format!("ore target predicate {ty}"))),
    }
}
fn scattered_ore(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,v:&Value,p:Pos)->FeatureResult<bool>{
    let size=int(get(v,"size")?)?;
    if !(0..=64).contains(&size){return Err(invalid("scattered ore size"));}
    let chance=v.get("discard_chance_on_air_exposure").map_or(Ok(0.0),probability)?;
    let count=r.next_int(size+1)?;
    for i in 0..count{
        let spread=i.min(7) as f32;
        let draw=|r:&mut FeatureRandom|(((r.next_float()-r.next_float())*spread+0.5).floor()) as i32;
        let q=p.offset(draw(r),draw(r),draw(r))?;
        if !tx.region.in_height(q){continue;}
        let previous=tx.read(q)?;
        for target in array(get(v,"targets")?)?{
            if !ore_target(tx,r,get(target,"target")?,previous)?{continue;}
            let skip_air=if chance<=0.0{true}else if chance>=1.0{false}else{r.next_float()>=chance};
            if !skip_air{
                let mut exposed=false;
                for face in SIX{let neighbor=face.offset(q)?;if !tx.region.in_height(neighbor)||tx.data.air(tx.read(neighbor)?)?{exposed=true;break;}}
                if exposed{continue;}
            }
            tx.write(q,tx.data.state_spec(get(target,"state")?)?)?;break;
        }
    }
    // Official scattered ore returns true even with zero replacements; the
    // separate report counts actual local changed blocks, not that boolean.
    Ok(true)
}


fn height_at(tx:&FeatureTxn<'_, '_>,p:Pos,kind:&str)->FeatureResult<i32>{
    // The integrated pinned 35,723-state LUT supplies these exact vanilla
    // heightmap predicates. Scan the same staged postimage as the feature.
    let kind=HeightmapKind::from_name(kind).ok_or_else(||missing(format!("heightmap {kind}")))?;
    for y in tx.region.build_height.clone().rev(){
        let id=tx.read(Pos::new(p.x,y,p.z))?;
        if kind.matches_state(id).ok_or_else(||missing(format!("heightmap state {id}")))?{return Ok(y+1);}
    }
    Ok(tx.region.build_height.start)
}

fn biome_allows(tx:&FeatureTxn<'_, '_>,p:Pos,top:Option<&str>)->FeatureResult<bool>{
    let id=top.ok_or_else(||invalid("biome filter without top-level placed feature"))?;
    let biome=tx.region.biome_at(p)?;
    let def=tx.data.assets.registries["biome"].get(biome).ok_or_else(||invalid(format!("unknown generated biome {biome}")))?;
    for holder in array(get(def,"features")?)?{
        // The pinned MC 26.3 biome files contain actual direct holder lists
        // (697 lists across 67 biomes). Do not infer a biome feature tag.
        if let Some(tag)=holder.as_str(){return Err(missing(format!("placed feature biome tag {tag}")));}
        if array(holder)?.iter().any(|v|v.as_str()==Some(id)){return Ok(true);}
    }
    Ok(false)
}
fn modifier_positions(tx:&FeatureTxn<'_, '_>,r:&mut FeatureRandom,v:&Value,p:Pos,top:Option<&str>)->FeatureResult<Vec<Pos>>{
    match string(get(v,"type")?)?{
        "minecraft:count"=>{
            let n=sample_int(r,get(v,"count")?,0)?;
            if !(0..=4096).contains(&n){return Err(FeatureError::Capacity("placement count"));}
            Ok(vec![p;n as usize])
        }
        "minecraft:in_square"=>Ok(vec![p.offset(r.next_int(16)?,0,r.next_int(16)?)?]),
        "minecraft:rarity_filter"=>{
            let chance=int(get(v,"chance")?)?;
            if chance<=0{return Err(invalid("rarity chance"));}
            Ok(if r.next_float()<1.0/chance as f32{vec![p]}else{vec![]})
        }
        "minecraft:random_chance"=>Ok(if r.next_float()<probability(get(v,"chance")?)?{vec![p]}else{vec![]}),
        "minecraft:noise_based_count"=>{
            let factor=finite_f64(get(v,"noise_factor")?)?;
            if factor<=0.0{return Err(invalid("noise factor"));}
            let offset=v.get("noise_offset").map_or(Ok(0.0),finite_f64)?;
            let ratio=int(get(v,"noise_to_count_ratio")?)?;
            let value=f64::from(biome_info_noise(tx.data,f64::from(p.x)/factor,f64::from(p.z)/factor));
            let n=((value+offset)*f64::from(ratio)).ceil() as i32;
            if n>4096{return Err(FeatureError::Capacity("noise count"));}
            Ok(vec![p;n.max(0) as usize])
        }
        "minecraft:noise_threshold_count"=>{
            let value=f64::from(biome_info_noise(tx.data,f64::from(p.x)/200.0,f64::from(p.z)/200.0));
            let key=if value<finite_f64(get(v,"noise_level")?)?{"below_noise"}else{"above_noise"};
            let n=int(get(v,key)?)?;if n>4096{return Err(FeatureError::Capacity("noise threshold count"));}
            Ok(vec![p;n.max(0) as usize])
        }
        "minecraft:fixed_placement"=>{
            let mut out=Vec::new();
            for v in array(get(v,"positions")?)?{
                let coords=array(v)?;if coords.len()!=3{return Err(invalid("fixed placement position"));}
                let q=Pos::new(int(&coords[0])?,int(&coords[1])?,int(&coords[2])?);
                if q.chunk()==p.chunk(){out.push(q);}
            }Ok(out)
        }
        "minecraft:height_range"=>{
            let height=if let Some(h)=v.get("height"){sample_height(r,h,tx.region,0)?}
                else{
                    // In 26.3 the uniform-height alternative is represented
                    // directly on HeightRangePlacement rather than nested.
                    let uniform=serde_json::json!({"type":"minecraft:uniform","min_inclusive":get(v,"min_inclusive")?,"max_inclusive":get(v,"max_inclusive")?});
                    sample_height(r,&uniform,tx.region,0)?
                };
            Ok(vec![Pos::new(p.x,height,p.z)])
        }
        "minecraft:heightmap"=>{
            let y=height_at(tx,p,string(get(v,"heightmap")?)?)?;Ok(vec![Pos::new(p.x,y,p.z)])
        }
        "minecraft:offset"=>{
            let dx=sample_int(r,get(v,"x")?,0)?;let dy=sample_int(r,get(v,"y")?,0)?;let dz=sample_int(r,get(v,"z")?,0)?;
            Ok(vec![p.offset(dx,dy,dz)?])
        }
        "minecraft:block_predicate_filter"=>Ok(if predicate(tx,get(v,"predicate")?,p,0)?{vec![p]}else{vec![]}),
        "minecraft:biome"=>Ok(if biome_allows(tx,p,top)?{vec![p]}else{vec![]}),
        "minecraft:environment_scan"=>{
            let dir=Face::parse(string(get(v,"direction_of_search")?)?)?;
            let limit=int(get(v,"max_steps")?)?;
            if !(1..=64).contains(&limit){return Err(invalid("environment scan steps"));}
            let allowed=|q|v.get("allowed_search_condition").map_or(Ok(true),|c|predicate(tx,c,q,0));
            let target=get(v,"target_condition")?;let mut q=p;
            if !allowed(q)?{return Ok(vec![]);}
            for _ in 0..limit{
                if predicate(tx,target,q,0)?{return Ok(vec![q]);}
                q=dir.offset(q)?;
                if !tx.region.in_height(q){return Ok(vec![]);}
                if !allowed(q)?{break;}
            }
            Ok(if predicate(tx,target,q,0)?{vec![q]}else{vec![]})
        }
        "minecraft:surface_relative_threshold_filter"=>{
            let surface=height_at(tx,p,string(get(v,"heightmap")?)?)?;
            let lo=int_field(v,"min_inclusive",i32::MIN)?;let hi=int_field(v,"max_inclusive",i32::MAX)?;
            let delta=i64::from(p.y)-i64::from(surface);
            Ok(if (i64::from(lo)..=i64::from(hi)).contains(&delta){vec![p]}else{vec![]})
        }
        ty=>Err(missing(format!("placement modifier {ty}"))),
    }
}
/// A generator's global FeatureSorter index, not the position of the entry
/// in an individual biome array. FIN must provide actual sorted indices for
/// that biome source; this standalone core never invents them from key order.
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct FeatureInvocation{pub step_index:u8,pub feature_index:i32,pub placed_feature:String}
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct FeaturePlacementIssue{pub step_index:u8,pub feature_index:i32,pub placed_feature:String,pub position:Pos,pub error:String}
#[derive(Clone,Debug,Default,PartialEq,Eq)]
pub struct FeatureDecorationReport{
    pub placed:usize,pub skipped:usize,pub changed_blocks:usize,pub postprocess_positions:usize,pub errors:Vec<FeaturePlacementIssue>,
}
impl FeatureDecorationReport{
    fn error(&mut self,inv:&FeatureInvocation,p:Pos,error:FeatureError){
        self.errors.push(FeaturePlacementIssue{step_index:inv.step_index,feature_index:inv.feature_index,
            placed_feature:inv.placed_feature.clone(),position:p,error:error.to_string()});
    }
}
struct AttemptBudget{remaining:usize}
impl AttemptBudget{
    fn consume(&mut self)->FeatureResult<()>{
        self.remaining=self.remaining.checked_sub(1).ok_or(FeatureError::Capacity("placement chain work"))?;Ok(())
    }
}
fn configured_value(data:&OfficialFeatureData<'_>,v:&Value)->FeatureResult<Value>{
    if let Some(id)=v.as_str(){Ok(data.configured(id)?.clone())}else{obj(v)?;Ok(v.clone())}
}
fn placed_value(data:&OfficialFeatureData<'_>,v:&Value)->FeatureResult<Value>{
    if let Some(id)=v.as_str(){Ok(data.placed(id)?.clone())}else{obj(v)?;Ok(v.clone())}
}

fn apply_extended(tx:&mut FeatureTxn<'_, '_>,plan:crate::worldgen_features_ext::StagedFeaturePlan)->FeatureResult<bool>{
    if !plan.completed{return Ok(false);}
    // Validate all preimages against the still-open transaction before staging.
    for write in &plan.writes{
        let q=Pos::new(write.pos[0],write.pos[1],write.pos[2]);
        if tx.read(q)?!=write.before{return Err(invalid("extended feature stale preimage"));}
        tx.data.state(write.state_id)?;
        if tx.region.contains_entity(q)?{return Err(FeatureError::BlockEntity(q));}
    }
    for &[x,y,z] in &plan.postprocess{tx.read(Pos::new(x,y,z))?;}
    for write in plan.writes{tx.write(Pos::new(write.pos[0],write.pos[1],write.pos[2]),write.state_id)?;}
    for [x,y,z] in plan.postprocess{tx.mark_postprocess(Pos::new(x,y,z))?;}
    Ok(true)
}
fn extended_feature(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,v:&Value,p:Pos)->FeatureResult<bool>{
    let plan=crate::worldgen_features_ext::stage_feature(tx.data.assets,&*tx.region,&tx.writes,&mut r.source,v,[p.x,p.y,p.z])
        .map_err(|e|missing(e.to_string()))?;
    apply_extended(tx,plan)
}

fn configured_attempt(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,v:&Value,p:Pos,
    budget:&mut AttemptBudget,depth:usize)->FeatureResult<bool>{
    if depth>MAX_RECURSION{return Err(FeatureError::Capacity("configured feature recursion"));}
    budget.consume()?;
    if !tx.region.in_height(p){return Ok(false);}
    match string(get(v,"type")?)?{
        "minecraft:tree"=>tree_feature(tx,r,v,p),
        "minecraft:simple_block"=>simple_block(tx,r,v,p),
        "minecraft:disk"=>disk(tx,r,v,p),
        "minecraft:scattered_ore"=>scattered_ore(tx,r,v,p),
        "minecraft:ore"|"minecraft:block_column"|"minecraft:end_island"|"minecraft:end_gateway"|"minecraft:spring_feature"|"minecraft:monster_room"|"minecraft:huge_red_mushroom"|"minecraft:huge_brown_mushroom"|"minecraft:bamboo"|"minecraft:delta_feature"=>extended_feature(tx,r,v,p),
        "minecraft:random_selector"=>{
            for f in array(get(v,"features")?)?{
                if r.next_float()<probability(get(f,"chance")?)?{
                    return nested_placed(tx,r,get(f,"feature")?,p,budget,depth+1);
                }
            }
            nested_placed(tx,r,get(v,"default")?,p,budget,depth+1)
        }
        "minecraft:random_boolean_selector"=>{
            let key=if r.bits(1)!=0{"feature_true"}else{"feature_false"};
            nested_placed(tx,r,get(v,key)?,p,budget,depth+1)
        }
        "minecraft:simple_random_selector"=>{
            let list=array(get(v,"features")?)?;
            let n=i32::try_from(list.len()).map_err(|_|invalid("selector size"))?;
            let index=r.next_int(n)? as usize;
            nested_placed(tx,r,&list[index],p,budget,depth+1)
        }
        "minecraft:weighted_random_selector"=>{
            let chosen=weighted(r,array(get(v,"features")?)?)?;
            nested_placed(tx,r,chosen,p,budget,depth+1)
        }
        "minecraft:sequence"=>{
            for feature in array(get(v,"features")?)?{
                if !nested_placed(tx,r,feature,p,budget,depth+1)?{return Ok(false);}
            }Ok(true)
        }
        "minecraft:no_op"=>Ok(true),
        ty=>Err(missing(format!("configured feature {ty}"))),
    }
}
fn nested_placed(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,v:&Value,p:Pos,
    budget:&mut AttemptBudget,depth:usize)->FeatureResult<bool>{
    if depth>MAX_RECURSION{return Err(FeatureError::Capacity("placed feature recursion"));}
    let placed=placed_value(tx.data,v)?;
    let feature=configured_value(tx.data,get(&placed,"feature")?)?;
    nested_chain(tx,r,PlacementChain{feature:&feature,mods:array(get(&placed,"placement")?)?,at:0},p,budget,depth)
}
struct PlacementChain<'a>{feature:&'a Value,mods:&'a [Value],at:usize}
fn nested_chain(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,chain:PlacementChain<'_>,p:Pos,
    budget:&mut AttemptBudget,depth:usize)->FeatureResult<bool>{
    let PlacementChain{feature,mods,at}=chain;
    budget.consume()?;
    if mods.len()>MAX_RECURSION{return Err(FeatureError::Capacity("placement chain length"));}
    if at==mods.len(){
        let checkpoint=tx.writes.clone();let effects=tx.postprocess.clone();
        let result=configured_attempt(tx,r,feature,p,budget,depth);
        if !matches!(result,Ok(true)){tx.writes=checkpoint;tx.postprocess=effects;}
        return result;
    }
    let positions=modifier_positions(tx,r,&mods[at],p,None)?;
    let mut success=false;
    for q in positions{
        // 26.3 FeaturePlacer pushes emitted positions in reverse onto a
        // stack, then consumes them in original order. Subsequent modifier
        // and feature RNG consumption interleaves with each branch.
        let one=nested_chain(tx,r,PlacementChain{feature,mods,at:at+1},q,budget,depth)?;
        success|=one;
    }
    Ok(success)
}
fn root_chain(tx:&mut FeatureTxn<'_, '_>,r:&mut FeatureRandom,chain:PlacementChain<'_>,p:Pos,
    inv:&FeatureInvocation,budget:&mut AttemptBudget,report:&mut FeatureDecorationReport)->FeatureResult<()>{
    let PlacementChain{feature,mods,at}=chain;
    budget.consume()?;
    if mods.len()>MAX_RECURSION{return Err(FeatureError::Capacity("placement chain length"));}
    if at==mods.len(){
        tx.discard();
        match configured_attempt(tx,r,feature,p,budget,0){
            Ok(true)=>match tx.commit(){
                Ok((blocks,effects))=>{
                    if blocks==0&&effects==0{report.skipped+=1;}else{
                        report.placed+=1;report.changed_blocks+=blocks;report.postprocess_positions+=effects;
                    }
                }
                Err(e)=>{tx.discard();report.error(inv,p,e);}
            },
            Ok(false)=>{tx.discard();report.skipped+=1;},
            Err(e)=>{tx.discard();report.error(inv,p,e);}
        }
        return Ok(());
    }
    let positions=match modifier_positions(tx,r,&mods[at],p,Some(&inv.placed_feature)){
        Ok(v)=>v,Err(e)=>{report.error(inv,p,e);return Ok(());}
    };
    if positions.is_empty(){report.skipped+=1;}
    for q in positions{root_chain(tx,r,PlacementChain{feature,mods,at:at+1},q,inv,budget,report)?;}
    Ok(())
}
/// Local full attempt isolation. Prior successful postimages are retained
/// when a distinct attempt fails. No native world, chunk publication, block
/// entities, feature-order sorting or authoritative protochunk lighting is
/// manufactured; caller owns the region and ordered feature indices.
pub fn decorate_region(data:&OfficialFeatureData<'_>,region:&mut DecorationRegion,world_seed:i64,
    center_chunk:(i32,i32),invocations:&[FeatureInvocation])->FeatureResult<FeatureDecorationReport>{
    if !region.chunks.contains_key(&center_chunk){return Err(FeatureError::MissingChunk(center_chunk));}
    let x=center_chunk.0.checked_mul(16).ok_or_else(||invalid("chunk x"))?;
    let z=center_chunk.1.checked_mul(16).ok_or_else(||invalid("chunk z"))?;
    let origin=Pos::new(x,region.build_height.start,z);
    let mut prior=None;
    for inv in invocations{
        let key=(inv.step_index,inv.feature_index);
        if inv.step_index>10||inv.feature_index<0||prior.is_some_and(|p|p>=key){return Err(invalid("feature invocation order or index"));}
        data.placed(&inv.placed_feature)?;prior=Some(key);
    }
    let seed=FeatureRandom::decoration_seed(world_seed,x,z);let mut report=FeatureDecorationReport::default();
    for inv in invocations{
        let mut r=FeatureRandom::from_seed(FeatureRandom::feature_seed(seed,inv.feature_index,i32::from(inv.step_index)));
        let row=data.placed(&inv.placed_feature)?;
        let feature=configured_value(data,get(row,"feature")?)?;
        let modifiers=array(get(row,"placement")?)?;
        let mut budget=AttemptBudget{remaining:65_536};
        let mut tx=FeatureTxn::new(region,data);
        if let Err(error)=root_chain(&mut tx,&mut r,PlacementChain{feature:&feature,mods:modifiers,at:0},origin,inv,&mut budget,&mut report){
            tx.discard();report.error(inv,origin,error);
        }
    }
    Ok(report)
}
/// Direct, real configured-feature execution for an already selected position.
/// Useful for the tree/camp-like standalone engine; not a claim that the
/// native placement chain or global feature indices have been established.
pub fn execute_configured_feature(data:&OfficialFeatureData<'_>,region:&mut DecorationRegion,
    configured_id:&str,position:Pos,seed:i64)->FeatureResult<(usize,usize)>{
    let v=data.configured(configured_id)?;
    let mut r=FeatureRandom::from_seed(seed);
    let mut tx=FeatureTxn::new(region,data);let mut budget=AttemptBudget{remaining:65_536};
    if configured_attempt(&mut tx,&mut r,v,position,&mut budget,0)?{tx.commit()}else{Ok((0,0))}
}

/// MC 26.3 FeatureSorter.buildFeaturesPerStep on the pinned holder IDs.
/// The input is the generator's possibleBiomes encounter order (the Java
/// constructor uses List.copyOf(biomeSource.possibleBiomes())). Registry IDs
/// identify the same holder throughout these official direct lists.
#[derive(Clone,Debug)]
pub struct FeatureSorter{
    steps:Vec<Vec<String>>,
    possible:BTreeSet<String>,
    positions:BTreeMap<(u8,String),i32>,
}
type SortNode=(u8,usize);
impl FeatureSorter{
    pub fn build(data:&OfficialFeatureData<'_>,ordered_possible_biomes:&[String])->FeatureResult<Self>{
        let mut ids=BTreeMap::<String,usize>::new();let mut names=Vec::new();
        let mut adjacency=BTreeMap::<SortNode,BTreeSet<SortNode>>::new();
        let mut possible=BTreeSet::new();let mut step_count=0usize;
        for biome in ordered_possible_biomes{
            if !possible.insert(biome.clone()){return Err(invalid(format!("duplicate possible biome {biome}")));}
            let definition=data.assets.registries["biome"].get(biome).ok_or_else(||invalid(format!("unknown possible biome {biome}")))?;
            let holders=array(get(definition,"features")?)?;
            if holders.len()>11{return Err(invalid("feature step count"));}
            step_count=step_count.max(holders.len());
            let mut flat=Vec::new();
            for (step,list) in holders.iter().enumerate(){
                // All pinned biome lists are direct located holder IDs.
                // Preserve their exact encounter ordering, not key sorting.
                for v in array(list)?{
                    let id=string(v)?;data.placed(id)?;
                    let global=if let Some(&n)=ids.get(id){n}else{
                        let n=names.len();names.push(id.to_owned());ids.insert(id.to_owned(),n);n
                    };
                    flat.push((step as u8,global));
                }
            }
            for (i,&n) in flat.iter().enumerate(){
                let edges=adjacency.entry(n).or_default();
                if let Some(&next)=flat.get(i+1){edges.insert(next);}
            }
        }
        // Java TreeMap/TreeSet comparator = (step, first-discovered ID).
        // Graph.depthFirstSearch marks gray, visits outgoing TreeSet in
        // comparator order, marks black and emits postorder. Iterative DFS
        // here avoids recursion-depth dependence without changing order.
        let mut finished=BTreeSet::new();let mut active=BTreeSet::new();let mut postorder=Vec::new();
        for &root in adjacency.keys(){
            if finished.contains(&root){continue;}
            active.insert(root);
            let mut stack=vec![(root,adjacency[&root].iter().copied().collect::<Vec<_>>(),0usize)];
            while let Some((node,edges,next))=stack.last_mut(){
                if let Some(&neighbor)=edges.get(*next){
                    *next+=1;
                    if finished.contains(&neighbor){continue;}
                    if active.contains(&neighbor){
                        return Err(invalid(format!("feature order cycle at step {} feature {}",neighbor.0,names[neighbor.1])));
                    }
                    active.insert(neighbor);
                    let children=adjacency.get(&neighbor).ok_or_else(||invalid("feature graph node absent"))?.iter().copied().collect();
                    stack.push((neighbor,children,0));
                }else{
                    let done=*node;stack.pop();active.remove(&done);finished.insert(done);postorder.push(done);
                }
            }
        }
        postorder.reverse();
        let mut steps=vec![Vec::new();step_count];let mut positions=BTreeMap::new();
        for (step,global) in postorder{
            let list=&mut steps[usize::from(step)];let index=i32::try_from(list.len()).map_err(|_|invalid("feature index overflow"))?;
            let id=names[global].clone();
            if positions.insert((step,id.clone()),index).is_some(){return Err(invalid("duplicate sorted feature identity"));}
            list.push(id);
        }
        Ok(Self{steps,possible,positions})
    }
    /// Official Overworld MultiNoiseBiomeSource encounter order from the pinned parameter list.
    pub fn overworld(data:&OfficialFeatureData<'_>)->FeatureResult<Self>{Self::build(data,&data.overworld_biomes)}
    pub fn steps(&self)->&[Vec<String>]{&self.steps}
    pub fn index(&self,step:u8,feature:&str)->Option<i32>{self.positions.get(&(step,feature.to_owned())).copied()}
    /// ChunkGenerator.applyBiomeDecoration unions the actual chunk-section
    /// biome holder values from the full 3x3 neighborhood, retains possible
    /// biomes, collects the global indices for each step and sorts them.
    pub fn select_for_chunk(&self,data:&OfficialFeatureData<'_>,region:&DecorationRegion,center:(i32,i32))->FeatureResult<Vec<FeatureInvocation>>{
        let mut region_biomes=BTreeSet::new();
        for dz in -1i32..=1{for dx in -1i32..=1{
            let x=center.0.checked_add(dx).ok_or_else(||invalid("biome neighbor x"))?;
            let z=center.1.checked_add(dz).ok_or_else(||invalid("biome neighbor z"))?;
            let chunk=region.chunks.get(&(x,z)).ok_or(FeatureError::MissingChunk((x,z)))?;
            let first=((region.build_height.start>>4)-MIN_SECTION_Y) as usize;
            let end=((region.build_height.end>>4)-MIN_SECTION_Y) as usize;
            for section in &chunk.sections[first..end]{
                for by in 0..4{for bz in 0..4{for bx in 0..4{
                    let b=section.biomes.get_biome(bx,by,bz);
                    if self.possible.contains(b){region_biomes.insert(b.to_owned());}
                }}}
            }
        }}
        let mut selected=BTreeSet::new();
        for b in region_biomes{
            let definition=data.assets.registries["biome"].get(&b).ok_or_else(||invalid("sorted biome disappeared"))?;
            for (step,list) in array(get(definition,"features")?)?.iter().enumerate(){
                for v in array(list)?{
                    let id=string(v)?;
                    let index=self.index(step as u8,id).ok_or_else(||invalid(format!("missing global feature index {id} step {step}")))?;
                    selected.insert((step as u8,index));
                }
            }
        }
        let mut out=Vec::with_capacity(selected.len());
        for (step_index,feature_index) in selected{
            let placed_feature=self.steps[usize::from(step_index)][feature_index as usize].clone();
            out.push(FeatureInvocation{step_index,feature_index,placed_feature});
        }
        Ok(out)
    }
}
pub fn decorate_sorted_region(data:&OfficialFeatureData<'_>,region:&mut DecorationRegion,world_seed:i64,
    center_chunk:(i32,i32),sorter:&FeatureSorter)->FeatureResult<FeatureDecorationReport>{
    let selected=sorter.select_for_chunk(data,region,center_chunk)?;
    decorate_region(data,region,world_seed,center_chunk,&selected)
}

// Legacy-seeded feature noise is not the named Xoroshiro terrain stream.
// The official NoiseBasedStateProvider passes a WorldgenRandom wrapping
// LegacyRandomSource to NormalNoise.create. That delegates forkPositional
// to the 48-bit source; each octave hashes its name with Java String.hashCode.
// Gradient math/normalization uses the same source-evidenced MC 26.3
// equations as worldgen::NamedWorldgenNoise, but with the correct source
// and without a named Xoroshiro factory. Independent feature-noise vectors
// were not run in this no-new-tests ticket.
#[derive(Clone,Debug)]
struct LegacyNoiseRandom{state:u64}
impl LegacyNoiseRandom{
    fn new(seed:i64)->Self{Self{state:(seed as u64^25_214_903_917)&((1u64<<48)-1)}}
    fn bits(&mut self,n:u32)->i32{
        self.state=self.state.wrapping_mul(25_214_903_917).wrapping_add(11)&((1u64<<48)-1);
        (self.state>>(48-n)) as i32
    }
    fn next_int(&mut self,bound:i32)->i32{
        if bound&(bound-1)==0{return ((i64::from(bound)*i64::from(self.bits(31)))>>31) as i32;}
        loop{let bits=self.bits(31);let v=bits%bound;if bits.wrapping_sub(v).wrapping_add(bound-1)>=0{return v;}}
    }
    fn next_long(&mut self)->i64{(i64::from(self.bits(32))<<32).wrapping_add(i64::from(self.bits(32)))}
    fn next_double(&mut self)->f64{((i64::from(self.bits(26))<<27)+i64::from(self.bits(27))) as f64*(1.0/9_007_199_254_740_992.0)}
    fn positional(seed:i64,name:&str)->Self{
        let hash=name.encode_utf16().fold(0i32,|h,c|h.wrapping_mul(31).wrapping_add(i32::from(c)));
        Self::new(seed^i64::from(hash))
    }
}
const FEATURE_GRADIENTS:[[f32;3];16]=[
    [1.,1.,0.],[-1.,1.,0.],[1.,-1.,0.],[-1.,-1.,0.],
    [1.,0.,1.],[-1.,0.,1.],[1.,0.,-1.],[-1.,0.,-1.],
    [0.,1.,1.],[0.,-1.,1.],[0.,1.,-1.],[0.,-1.,-1.],
    [1.,1.,0.],[0.,-1.,1.],[-1.,1.,0.],[0.,-1.,-1.],
];
fn feature_noise_wrap(x:f64)->f64{
    const PERIOD:f64=33_554_432.0;
    let half=f64::from_bits((PERIOD/2.).to_bits()-1);
    if x>=-half&&x<half{x}else{x-(x/PERIOD+0.5).floor()*PERIOD}
}
#[derive(Debug,Clone)]
struct LegacyGradient{offset:[f64;3],perm:[u8;256]}
impl LegacyGradient{
    fn new(r:&mut LegacyNoiseRandom,scale:f64)->Self{
        let offset=std::array::from_fn(|_|r.next_double()*scale);
        let mut perm=std::array::from_fn(|i|i as u8);
        for i in 0..256{let j=i+r.next_int((256-i) as i32) as usize;perm.swap(i,j);}
        Self{offset,perm}
    }
    fn permute(&self,i:i32)->i32{i32::from(self.perm[(i&255) as usize])}
    fn perlin(&self,pos:[f64;3])->f32{
        let shifted:[f64;3]=std::array::from_fn(|i|feature_noise_wrap(pos[i])+self.offset[i]);
        let base=shifted.map(|x|x.floor() as i32);
        let d:[f32;3]=std::array::from_fn(|i|(shifted[i]-f64::from(base[i])) as f32);
        let lerp=|t:f32,a:f32,b:f32|a+t*(b-a);
        let q=|t:f32|t*t*t*(t*(t*6.0-15.0)+10.0);
        let corner=|x:i32,y:i32,z:i32|{
            let g=FEATURE_GRADIENTS[(self.permute(self.permute(self.permute(base[0]+x)+base[1]+y)+base[2]+z)&15) as usize];
            g[0]*(d[0]-x as f32)+g[1]*(d[1]-y as f32)+g[2]*(d[2]-z as f32)
        };
        let [tx,ty,tz]=d.map(q);
        let plane=|z|lerp(ty,lerp(tx,corner(0,0,z),corner(1,0,z)),lerp(tx,corner(0,1,z),corner(1,1,z)));
        lerp(tz,plane(0),plane(1))
    }
    fn simplex2(&self,x:f64,z:f64)->f32{
        let x=x+self.offset[0];let z=z+self.offset[1];
        let f2=0.5*(3.0f64.sqrt()-1.0);let g2=(3.0-3.0f64.sqrt())/6.0;
        let skew=(x+z)*f2;let i=(x+skew).floor() as i32;let j=(z+skew).floor() as i32;
        let unskew=f64::from(i.wrapping_add(j))*g2;
        let x0=x-(f64::from(i)-unskew);let z0=z-(f64::from(j)-unskew);
        let(ix,iz)=if x0>z0{(1,0)}else{(0,1)};
        let x1=x0-f64::from(ix)+g2;let z1=z0-f64::from(iz)+g2;
        let x2=x0-1.0+2.0*g2;let z2=z0-1.0+2.0*g2;
        let i=i&255;let j=j&255;
        let g0=self.permute(i+self.permute(j))%12;
        let g1=self.permute(i+ix+self.permute(j+iz))%12;
        let g2i=self.permute(i+1+self.permute(j+1))%12;
        let corner=|g:i32,x:f64,z:f64|{
            let t=0.5-x*x-z*z-0.0;
            if t<0.0{0.0}else{let t=t*t;let [a,b,c]=FEATURE_GRADIENTS[g as usize].map(f64::from);t*t*(a*x+b*z+c*0.0)}
        };
        (70.0*(corner(g0,x0,z0)+corner(g1,x1,z1)+corner(g2i,x2,z2))) as f32
    }
}
#[derive(Debug)]
struct LegacyFeatureNoise{layers:Vec<(LegacyGradient,f64,f32)>}
impl LegacyFeatureNoise{
    fn new(seed:i64,params:&Value)->FeatureResult<Self>{
        let base=int(get(params,"base_octave")?)?;
        let amplitude=get(params,"base_amplitude")?.as_f64().filter(|v|v.is_finite()&&*v>=0.0).ok_or_else(||invalid("noise base amplitude"))?;
        let count=int_field(params,"octave_count",1)?;
        if !(-32..=32).contains(&base)||!(1..=32).contains(&count){return Err(invalid("normal noise octave range"));}
        if let Some(n)=params.get("normalization") && !matches!(n.as_str(),Some("enabled")|Some("minecraft:enabled")){return Err(missing("normal noise normalization variant"));}
        let modifiers=if let Some(v)=params.get("amplitude_modifiers"){
            let list=array(v)?;if list.len()!=count as usize{return Err(invalid("octave modifier count"));}
            list.iter().map(|v|v.as_f64().filter(|v|v.is_finite()).ok_or_else(||invalid("octave modifier"))).collect::<FeatureResult<Vec<_>>>()?
        }else{vec![1.0;count as usize]};
        let mut r=LegacyNoiseRandom::new(seed);
        let factories=[r.next_long(),r.next_long()];
        let mut frequency=2.0f64.powi(base);
        let mut amp=amplitude*(0.5f64.powi(1-count)/(0.5f64.powi(-count)-1.0));
        let mut deviation=0.0;let mut abs_sum=0.0;let mut compensation=0.0;let mut octaves=Vec::new();
        for(i,m)in modifiers.into_iter().enumerate(){
            if m!=0.0{
                let a=amp*m;let term=0.2702247831245211*a.abs();deviation+=term*term;
                let compensated=a.abs()-compensation;let s=abs_sum+compensated;
                compensation=(s-abs_sum)-compensated;abs_sum=s;
                octaves.push((base+i as i32,frequency,a));
            }
            amp*=0.5;frequency*=2.0;
        }
        let norm=if deviation==0.0{0.0}else{((abs_sum-compensation)*(1.0/3.0))/(deviation.sqrt()*2.0f64.sqrt())};
        if !norm.is_finite(){return Err(invalid("normal noise normalization"));}
        let mut layers=Vec::with_capacity(octaves.len()*2);
        for(i,f,a)in octaves{
            let key=format!("octave_{i}");
            let amplitude=(a*norm) as f32;
            for (factory,scale) in [(factories[0],1.0),(factories[1],1.0181268882175227)]{
                layers.push((LegacyGradient::new(&mut LegacyNoiseRandom::positional(factory,&key),256.0),f*scale,amplitude));
            }
        }
        Ok(Self{layers})
    }
    fn sample(&self,p:[f64;3])->f32{
        let mut result=0.0f32;
        for (g,f,a) in &self.layers{result+=*a*g.perlin(p.map(|v|v * *f));}
        result
    }
}
fn noise_sample(data:&OfficialFeatureData<'_>,seed:i64,params:&Value,scale:f32,p:Pos)->FeatureResult<f32>{
    if !scale.is_finite()||scale<=0.0{return Err(invalid("noise provider scale"));}
    let key=(seed,params.to_string());let mut cache=data.feature_noise.lock();
    if !cache.contains_key(&key){cache.insert(key.clone(),LegacyFeatureNoise::new(seed,params)?);}
    let noise=cache.get(&key).ok_or_else(||invalid("feature noise cache invariant"))?;
    let scale=f64::from(scale);Ok(noise.sample([f64::from(p.x)*scale,f64::from(p.y)*scale,f64::from(p.z)*scale]))
}
fn noise_index(value:f32,len:usize)->FeatureResult<usize>{
    if len==0||!value.is_finite(){return Err(invalid("noise provider state list/value"));}
    let v=((1.0+value)/2.0).clamp(0.0,0.9999);
    Ok((v*len as f32) as usize)
}
fn finite_f64(v:&Value)->FeatureResult<f64>{v.as_f64().filter(|v|v.is_finite()).ok_or_else(||invalid("expected finite double"))}
fn finite_f32(v:&Value)->FeatureResult<f32>{let f=finite_f64(v)? as f32;if f.is_finite(){Ok(f)}else{Err(invalid("expected finite float"))}}
fn noise_provider(data:&OfficialFeatureData<'_>,r:&mut FeatureRandom,v:&Value,p:Pos,kind:&str)->FeatureResult<u32>{
    let seed=get(v,"seed")?.as_i64().ok_or_else(||invalid("noise seed"))?;
    let scale=finite_f32(get(v,"scale")?)?;let params=get(v,"noise")?;
    let sample=|pos|noise_sample(data,seed,params,scale,pos);
    match kind{
        "minecraft:noise"=>{
            let states=array(get(v,"states")?)?;data.state_spec(&states[noise_index(sample(p)?,states.len())?])
        }
        "minecraft:noise_threshold"=>{
            let threshold=finite_f32(get(v,"threshold")?)?;
            let values=if sample(p)?<threshold{get(v,"low_states")?}
                else if r.next_float()<probability(get(v,"high_chance")?)?{get(v,"high_states")?}
                else{return data.state_spec(get(v,"default_state")?);};
            let states=array(values)?;let len=i32::try_from(states.len()).map_err(|_|invalid("noise state list"))?;
            data.state_spec(&states[r.next_int(len)? as usize])
        }
        "minecraft:dual_noise"=>{
            let slow_scale=finite_f32(get(v,"slow_scale")?)?;let slow=get(v,"slow_noise")?;
            let range=array(get(v,"variety")?)?;if range.len()!=2{return Err(invalid("noise variety range"));}
            let lo=int(&range[0])?;let hi=int(&range[1])?;
            if lo<1||hi<lo||hi>64{return Err(invalid("noise variety bounds"));}
            let slow_value=|p|noise_sample(data,seed,slow,slow_scale,p);
            let value=slow_value(p)?;
            let t=((f64::from(value)+1.0)/2.0).clamp(0.0,1.0);
            let count=(f64::from(lo)+t*f64::from(hi+1-lo)) as usize;
            let states=array(get(v,"states")?)?;let mut selected=Vec::with_capacity(count);
            for i in 0..count{
                let q=p.offset(i as i32*54_545,0,i as i32*34_234)?;
                selected.push(data.state_spec(&states[noise_index(slow_value(q)?,states.len())?])?);
            }
            Ok(selected[noise_index(sample(p)?,selected.len())?])
        }
        _=>Err(invalid("wrong noise provider dispatch")),
    }
}
fn biome_info_noise(data:&OfficialFeatureData<'_>,x:f64,z:f64)->f32{
    // Biome.BIOME_INFO_NOISE is SimplexNoise(WorldgenRandom(Legacy(2345)), true).
    // true means zero offsets, but GradientNoise still consumes all three
    // nextDouble draws before the 256-entry permutation.
    data.biome_info.simplex2(x,z)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::anvil::DecodedBiomeSection;
    use std::path::PathBuf;
    use std::sync::OnceLock;

    fn resolve_generated_dir() -> Option<PathBuf> {
        let has_assets = |dir: &Path| {
            dir.join("server.jar").is_file() && dir.join("reports/blocks.json").is_file()
        };
        if let Ok(reports_env) = std::env::var("ARROW_REPORTS_DIR") {
            let p = PathBuf::from(reports_env);
            if let Some(parent) = p.parent()
                && has_assets(parent)
            {
                return Some(parent.to_path_buf());
            }
        }
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()?
            .parent()?
            .to_path_buf();
        let direct = root.join("generated");
        if has_assets(&direct) {
            return Some(direct);
        }
        let dot_git = root.join(".git");
        if dot_git.is_file()
            && let Ok(text) = std::fs::read_to_string(&dot_git)
            && let Some(raw) = text.trim().strip_prefix("gitdir:")
        {
            let raw_path = PathBuf::from(raw.trim());
            let gitdir = if raw_path.is_absolute() {
                raw_path
            } else {
                root.join(raw_path)
            };
            let commondir_file = gitdir.join("commondir");
            if commondir_file.is_file()
                && let Ok(common_rel) = std::fs::read_to_string(&commondir_file)
            {
                let common_raw = PathBuf::from(common_rel.trim());
                let common = if common_raw.is_absolute() {
                    common_raw
                } else {
                    gitdir.join(common_raw)
                };
                if let Ok(canon) = common.canonicalize()
                    && let Some(main_root) = canon.parent()
                {
                    let cand = main_root.join("generated");
                    if has_assets(&cand) {
                        return Some(cand);
                    }
                }
            }
            if let Some(main_root) = gitdir
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
            {
                let cand = main_root.join("generated");
                if has_assets(&cand) {
                    return Some(cand);
                }
            }
        }
        None
    }

    static SHARED_ASSETS: OnceLock<WorldgenAssets> = OnceLock::new();
    static SHARED_FEATURES: OnceLock<OfficialFeatureData<'static>> = OnceLock::new();

    pub(crate) fn official_fixture() -> (&'static WorldgenAssets, &'static OfficialFeatureData<'static>) {
        let gen_dir = resolve_generated_dir()
            .expect("official MC 26.3 generated/ assets (server.jar + reports/blocks.json) must be present");
        let assets = SHARED_ASSETS.get_or_init(|| {
            WorldgenAssets::load(&gen_dir.join("server.jar"), &gen_dir.join("reports"))
                .expect("official MC 26.3 worldgen assets must load")
        });
        let data = SHARED_FEATURES.get_or_init(|| {
            OfficialFeatureData::load(assets, &gen_dir.join("server.jar"), &gen_dir.join("reports"))
                .expect("official MC 26.3 feature data must load")
        });
        (assets, data)
    }

    fn make_3x3_region(
        data: &OfficialFeatureData<'_>,
        biome: &str,
        layers: &[(std::ops::RangeInclusive<i32>, &str)],
    ) -> DecorationRegion {
        let mut chunks = BTreeMap::new();
        for cx in -1..=1 {
            for cz in -1..=1 {
                let mut chunk = DecodedChunk::empty(cx, cz);
                for sec in &mut chunk.sections {
                    sec.biomes = DecodedBiomeSection::Uniform(biome.to_owned());
                }
                for (range, block_name) in layers {
                    let state_id = data.default(block_name).expect("valid block name");
                    for y in range.clone() {
                        for lz in 0..16 {
                            for lx in 0..16 {
                                chunk.set_block(lx, y, lz, state_id);
                            }
                        }
                    }
                }
                chunks.insert((cx, cz), chunk);
            }
        }
        DecorationRegion::new(chunks, 63).expect("valid 3x3 DecorationRegion")
    }

    fn scan_box(
        data: &OfficialFeatureData<'_>,
        region: &DecorationRegion,
        x_range: std::ops::RangeInclusive<i32>,
        y_range: std::ops::RangeInclusive<i32>,
        z_range: std::ops::RangeInclusive<i32>,
    ) -> Vec<(Pos, ExactBlockState)> {
        let mut out = Vec::new();
        for x in x_range {
            for y in y_range.clone() {
                for z in z_range.clone() {
                    let p = Pos::new(x, y, z);
                    let id = region.state_at(p).expect("in-bounds state");
                    let st = data.state(id).expect("valid state");
                    if st.name != "minecraft:air" {
                        out.push((p, st.clone()));
                    }
                }
            }
        }
        out
    }

    #[test]
    fn wg3b2_official_feature_data_load_counts_and_fail_closed() {
        let gen_dir = resolve_generated_dir()
            .expect("official MC 26.3 generated/ assets must be present");
        let (assets, _) = official_fixture();
        let fresh = OfficialFeatureData::load(
            assets,
            &gen_dir.join("server.jar"),
            &gen_dir.join("reports"),
        )
        .expect("OfficialFeatureData::load must succeed on pinned MC 26.3 assets");

        assert_eq!(fresh.counts.configured, 240);
        assert_eq!(fresh.counts.placed, 273);
        assert_eq!(fresh.counts.trunk_types, 10);
        assert_eq!(fresh.counts.foliage_types, 12);
        assert_eq!(fresh.counts.provider_types, 10);
        assert_eq!(fresh.counts.modifier_types, 18);
        assert!(fresh.counts.block_tags > 0);

        let trunks = fresh
            .registered_types("trunk_placer_type")
            .expect("trunk_placer_type registry");
        assert!(trunks.contains("minecraft:poplar_trunk_placer"));
        assert!(trunks.contains("minecraft:cherry_trunk_placer"));

        let tags = fresh.block_tags();
        assert!(tags["minecraft:leaves"].contains("minecraft:oak_leaves"));
        assert!(tags["minecraft:jungle_logs"].contains("minecraft:jungle_log"));
        assert!(tags["minecraft:supports_vegetation"].contains("minecraft:grass_block"));
        assert!(tags["minecraft:prevents_nearby_leaf_decay"].contains("minecraft:oak_log"));

        // Fail-closed negative check: missing JAR path must return Err.
        assert!(
            OfficialFeatureData::load(
                assets,
                &gen_dir.join("nonexistent_server.jar"),
                &gen_dir.join("reports"),
            )
            .is_err()
        );
    }

    #[test]
    fn wg3b2_feature_sorter_overworld_and_all_67_biomes_zero_cycles() {
        let (assets, data) = official_fixture();

        // 1. Official Overworld MultiNoiseBiomeSource encounter order -> 0 cycles.
        let ow_sorter = FeatureSorter::overworld(data)
            .expect("FeatureSorter::overworld must succeed with 0 cycles");
        assert!(!ow_sorter.steps().is_empty());
        let ow_total: usize = ow_sorter.steps().iter().map(Vec::len).sum();
        assert!(ow_total > 100, "Overworld sorter must index >100 placed features, got {ow_total}");

        // 2. All 67 official MC 26.3 biomes -> 0 cycles.
        let all_biomes: Vec<String> = assets.registries["biome"].keys().cloned().collect();
        assert_eq!(all_biomes.len(), 67);
        let all_sorter = FeatureSorter::build(data, &all_biomes)
            .expect("FeatureSorter::build across all 67 MC 26.3 biomes must have 0 cycles");
        let all_total: usize = all_sorter.steps().iter().map(Vec::len).sum();
        assert!(all_total >= ow_total);

        // 3. select_for_chunk on 3x3 chunk neighborhood produces strictly ordered invocations.
        let region = make_3x3_region(data, "minecraft:plains", &[(60..=62, "minecraft:dirt"), (63..=63, "minecraft:grass_block")]);
        let selected = ow_sorter
            .select_for_chunk(data, &region, (0, 0))
            .expect("select_for_chunk on complete 3x3 neighborhood");
        assert!(!selected.is_empty());
        for pair in selected.windows(2) {
            assert!(
                (pair[0].step_index, pair[0].feature_index)
                    < (pair[1].step_index, pair[1].feature_index),
                "invocations must be strictly ordered"
            );
        }

        // 4. Missing neighbor chunk must fail closed with MissingChunk.
        let mut single = BTreeMap::new();
        single.insert((0, 0), DecodedChunk::empty(0, 0));
        let incomplete = DecorationRegion::new(single, 63).expect("single chunk region");
        assert!(matches!(
            ow_sorter.select_for_chunk(data, &incomplete, (0, 0)),
            Err(FeatureError::MissingChunk(_))
        ));
    }

    #[test]
    fn wg3b2_official_oak_cherry_orange_poplar_and_flower_meadow() {
        let (_, data) = official_fixture();

        // 1. Official minecraft:oak
        let mut oak_region = make_3x3_region(
            data,
            "minecraft:forest",
            &[(60..=62, "minecraft:dirt"), (63..=63, "minecraft:grass_block")],
        );
        let (oak_changed, _) =
            execute_configured_feature(data, &mut oak_region, "minecraft:oak", Pos::new(8, 64, 8), 101)
                .expect("minecraft:oak must execute cleanly");
        assert!(oak_changed > 20, "oak tree must place logs, leaves, and soil; got {oak_changed}");
        let below_oak = data.state(oak_region.state_at(Pos::new(8, 63, 8)).unwrap()).unwrap();
        assert_eq!(below_oak.name, "minecraft:dirt", "soil_beneath_tree must place dirt under oak trunk");
        let oak_blocks = scan_box(data, &oak_region, 3..=13, 64..=80, 3..=13);
        let oak_logs = oak_blocks.iter().filter(|(_, s)| s.name == "minecraft:oak_log").count();
        let oak_leaves: Vec<_> = oak_blocks
            .iter()
            .filter(|(_, s)| s.name == "minecraft:oak_leaves")
            .collect();
        assert!(oak_logs >= 4, "oak must have trunk >=4 logs, got {oak_logs}");
        assert!(oak_leaves.len() >= 20, "oak must have >=20 leaves, got {}", oak_leaves.len());
        for (_, leaf) in &oak_leaves {
            assert_eq!(leaf.properties.get("persistent").map(String::as_str), Some("false"));
            let dist: u8 = leaf.properties["distance"].parse().expect("numeric leaf distance");
            assert!((1..=6).contains(&dist), "oak leaf distance must be 1..=6, got {dist}");
        }

        // 2. Official minecraft:cherry
        let mut cherry_region = make_3x3_region(
            data,
            "minecraft:cherry_grove",
            &[(60..=62, "minecraft:dirt"), (63..=63, "minecraft:grass_block")],
        );
        let (cherry_changed, _) = execute_configured_feature(
            data,
            &mut cherry_region,
            "minecraft:cherry",
            Pos::new(8, 64, 8),
            202,
        )
        .expect("minecraft:cherry must execute cleanly");
        assert!(cherry_changed > 40, "cherry tree must place trunk, branches, and leaves");
        let cherry_blocks = scan_box(data, &cherry_region, -2..=18, 64..=90, -2..=18);
        let cherry_logs: Vec<_> = cherry_blocks
            .iter()
            .filter(|(_, s)| s.name == "minecraft:cherry_log")
            .collect();
        let cherry_leaves: Vec<_> = cherry_blocks
            .iter()
            .filter(|(_, s)| s.name == "minecraft:cherry_leaves")
            .collect();
        assert!(cherry_logs.len() >= 6);
        assert!(
            cherry_logs.iter().any(|(_, s)| matches!(s.properties.get("axis").map(String::as_str), Some("x" | "z"))),
            "cherry_trunk_placer must emit horizontal branch logs"
        );
        assert!(cherry_leaves.len() >= 30);
        for (_, leaf) in &cherry_leaves {
            assert_eq!(leaf.properties.get("persistent").map(String::as_str), Some("false"));
            let dist: u8 = leaf.properties["distance"].parse().expect("numeric cherry leaf distance");
            assert!((1..=7).contains(&dist));
        }

        // 3. Official minecraft:orange_poplar
        // 3a. Unmodified official JSON includes minecraft:shelf_mushroom -> fail closed with DeferredFeatureRule & zero writes.
        let mut poplar_fail_region = make_3x3_region(
            data,
            "minecraft:plains",
            &[(60..=62, "minecraft:dirt"), (63..=63, "minecraft:grass_block")],
        );
        let err = execute_configured_feature(
            data,
            &mut poplar_fail_region,
            "minecraft:orange_poplar",
            Pos::new(8, 64, 8),
            303,
        )
        .expect_err("unmodified orange_poplar must report deferred shelf_mushroom decorator");
        match err {
            FeatureError::DeferredFeatureRule(msg) => {
                assert!(
                    msg.contains("minecraft:shelf_mushroom"),
                    "expected shelf_mushroom in DeferredFeatureRule, got: {msg}"
                );
            }
            other => panic!("expected DeferredFeatureRule, got {other:?}"),
        }
        assert_eq!(
            data.state(poplar_fail_region.state_at(Pos::new(8, 64, 8)).unwrap()).unwrap().name,
            "minecraft:air",
            "failed orange_poplar attempt must not commit partial blocks"
        );

        // 3b. Official orange_poplar trunk & foliage config (with decorators cleared) runs poplar_trunk_placer + poplar_foliage_placer end-to-end.
        let mut poplar_cfg = data
            .configured("minecraft:orange_poplar")
            .expect("orange_poplar JSON")
            .clone();
        poplar_cfg
            .as_object_mut()
            .expect("orange_poplar object")
            .insert("decorators".to_owned(), serde_json::json!([]));
        let mut poplar_region = make_3x3_region(
            data,
            "minecraft:plains",
            &[(60..=62, "minecraft:dirt"), (63..=63, "minecraft:grass_block")],
        );
        let mut r = FeatureRandom::from_seed(303);
        let mut tx = FeatureTxn::new(&mut poplar_region, data);
        let mut budget = AttemptBudget { remaining: 65_536 };
        let placed = configured_attempt(&mut tx, &mut r, &poplar_cfg, Pos::new(8, 64, 8), &mut budget, 0)
            .expect("poplar trunk+foliage must execute");
        assert!(placed);
        let (poplar_changed, _) = tx.commit().expect("poplar commit");
        assert!(poplar_changed > 80, "orange_poplar must place trunk, branches, and canopy; got {poplar_changed}");
        let poplar_blocks = scan_box(data, &poplar_region, -2..=18, 64..=92, -2..=18);
        let poplar_logs: Vec<_> = poplar_blocks
            .iter()
            .filter(|(_, s)| s.name == "minecraft:poplar_log")
            .collect();
        let poplar_leaves: Vec<_> = poplar_blocks
            .iter()
            .filter(|(_, s)| s.name == "minecraft:orange_poplar_leaves")
            .collect();
        assert!(poplar_logs.len() >= 8);
        assert!(
            poplar_logs.iter().any(|(_, s)| matches!(s.properties.get("axis").map(String::as_str), Some("x" | "z"))),
            "poplar_trunk_placer must emit sideways branch logs"
        );
        assert!(poplar_leaves.len() >= 60);
        for (_, leaf) in &poplar_leaves {
            assert_eq!(leaf.properties.get("persistent").map(String::as_str), Some("false"));
            let dist: u8 = leaf.properties["distance"].parse().expect("numeric poplar leaf distance");
            assert!((1..=7).contains(&dist));
        }

        // 4. Official minecraft:flower_meadow (DualNoiseProvider with slow_noise base_octave=-10 + simple_block + tall_grass double plant)
        // Place sparse chunks across a 1,536-block span so slow_noise (wavelength ~1024 blocks) traverses multiple meadow flower patches.
        let grass_id = data.default("minecraft:grass_block").unwrap();
        let mut meadow_chunks = BTreeMap::new();
        let sample_chunks = [
            (0, 0), (16, 0), (32, 0), (48, 0), (64, 0), (80, 0),
            (0, 16), (32, 16), (64, 16), (0, 32), (32, 32), (64, 32),
            (16, 48), (48, 48), (80, 48), (0, 64), (32, 64), (64, 64),
        ];
        for (cx, cz) in sample_chunks {
            let mut chunk = DecodedChunk::empty(cx, cz);
            for sec in &mut chunk.sections {
                sec.biomes = DecodedBiomeSection::Uniform("minecraft:meadow".to_owned());
            }
            for lz in 0..16 {
                for lx in 0..16 {
                    chunk.set_block(lx, 63, lz, grass_id);
                }
            }
            meadow_chunks.insert((cx, cz), chunk);
        }
        let mut meadow_region = DecorationRegion::new(meadow_chunks, 63).expect("meadow region");
        let allowed_meadow: BTreeSet<&str> = [
            "minecraft:tall_grass",
            "minecraft:allium",
            "minecraft:poppy",
            "minecraft:azure_bluet",
            "minecraft:dandelion",
            "minecraft:cornflower",
            "minecraft:oxeye_daisy",
            "minecraft:short_grass",
        ]
        .into_iter()
        .collect();
        let mut seen_plants = BTreeSet::new();
        for (cx, cz) in sample_chunks {
            for lx in (0..16).step_by(4) {
                for lz in (0..16).step_by(4) {
                    let x = cx * 16 + lx;
                    let z = cz * 16 + lz;
                    let p = Pos::new(x, 64, z);
                    let (changed, _) = execute_configured_feature(
                        data,
                        &mut meadow_region,
                        "minecraft:flower_meadow",
                        p,
                        404 + i64::from(x * 31 + z),
                    )
                    .expect("flower_meadow must execute cleanly over grass_block");
                    assert!(changed == 1 || changed == 2);
                    let st = data.state(meadow_region.state_at(p).unwrap()).unwrap();
                    assert!(
                        allowed_meadow.contains(st.name.as_str()),
                        "unexpected flower_meadow state {}",
                        st.name
                    );
                    if st.name == "minecraft:tall_grass" {
                        assert_eq!(st.properties.get("half").map(String::as_str), Some("lower"));
                        let upper = data
                            .state(meadow_region.state_at(Pos::new(x, 65, z)).unwrap())
                            .unwrap();
                        assert_eq!(upper.name, "minecraft:tall_grass");
                        assert_eq!(upper.properties.get("half").map(String::as_str), Some("upper"));
                    }
                    seen_plants.insert(st.name.clone());
                }
            }
        }
        assert!(
            seen_plants.len() >= 4,
            "DualNoiseProvider flower_meadow must sample multiple official meadow states across 1024+ blocks, got {seen_plants:?}"
        );
    }

    #[test]
    fn wg3b2_leaf_bfs_distances_1_to_7_and_persistent_preservation() {
        let (_, data) = official_fixture();

        let mut region = make_3x3_region(data, "minecraft:forest", &[(63..=63, "minecraft:grass_block")]);
        let oak_log = data.default("minecraft:oak_log").unwrap();
        let leaf_dist7_persist = data
            .with_properties(
                data.default("minecraft:oak_leaves").unwrap(),
                [
                    ("distance".to_owned(), "7".to_owned()),
                    ("persistent".to_owned(), "true".to_owned()),
                    ("waterlogged".to_owned(), "false".to_owned()),
                ],
            )
            .unwrap();
        let existing_leaf_dist5_persist = data
            .with_properties(
                data.default("minecraft:oak_leaves").unwrap(),
                [
                    ("distance".to_owned(), "5".to_owned()),
                    ("persistent".to_owned(), "true".to_owned()),
                    ("waterlogged".to_owned(), "false".to_owned()),
                ],
            )
            .unwrap();
        let existing_leaf_dist1_persist = data
            .with_properties(
                data.default("minecraft:oak_leaves").unwrap(),
                [
                    ("distance".to_owned(), "1".to_owned()),
                    ("persistent".to_owned(), "true".to_owned()),
                    ("waterlogged".to_owned(), "false".to_owned()),
                ],
            )
            .unwrap();

        let log_pos = Pos::new(0, 64, 0);
        // Existing leaf adjacent to new leaf (1,64,0): shortest path from log is length 2 -> drops 5 -> 2, stays persistent=true.
        let existing_closer_pos = Pos::new(1, 64, 1);
        // Existing leaf adjacent to new leaf (2,64,0) with prior distance=1: path length is 3 -> stays min(3, 1) = 1, persistent=true.
        let existing_kept_pos = Pos::new(2, 64, 1);
        let mut logs = BTreeSet::new();
        let mut leaves = BTreeSet::new();
        logs.insert(log_pos);

        {
            let mut tx = FeatureTxn::new(&mut region, data);
            tx.write(existing_closer_pos, existing_leaf_dist5_persist).unwrap();
            tx.write(existing_kept_pos, existing_leaf_dist1_persist).unwrap();
            tx.commit().unwrap();
        }

        {
            let mut tx = FeatureTxn::new(&mut region, data);
            tx.write(log_pos, oak_log).unwrap();
            // Place 8 new leaves along +X at offsets 1..=8.
            for dx in 1..=8 {
                let p = Pos::new(dx, 64, 0);
                tx.write(p, leaf_dist7_persist).unwrap();
                leaves.insert(p);
            }
            update_leaf_distance(&mut tx, &logs, &leaves).expect("leaf BFS must succeed");
            tx.commit().unwrap();
        }

        // Exact BFS distances along +X: 1, 2, 3, 4, 5, 6, 7, 7; all new leaves become persistent=false.
        let expected_dists = [1u8, 2, 3, 4, 5, 6, 7, 7];
        for (idx, &expected) in expected_dists.iter().enumerate() {
            let p = Pos::new((idx + 1) as i32, 64, 0);
            let st = data.state(region.state_at(p).unwrap()).unwrap();
            assert_eq!(st.name, "minecraft:oak_leaves");
            assert_eq!(st.properties["distance"], expected.to_string(), "distance mismatch at dx={}", idx + 1);
            assert_eq!(st.properties["persistent"], "false", "new leaf must be non-persistent");
        }

        // Pre-existing adjacent leaf brought closer (5 -> 2) while preserving persistent=true.
        let existing_after = data.state(region.state_at(existing_closer_pos).unwrap()).unwrap();
        assert_eq!(existing_after.properties["distance"], "2");
        assert_eq!(existing_after.properties["persistent"], "true");

        // Pre-existing leaf with smaller prior distance (1 < 3) keeps prior distance and persistent=true.
        let kept_after = data.state(region.state_at(existing_kept_pos).unwrap()).unwrap();
        assert_eq!(kept_after.properties["distance"], "1");
        assert_eq!(kept_after.properties["persistent"], "true");
    }

    #[test]
    fn wg3b2_directional_vine_and_cocoa_decorators() {
        let (_, data) = official_fixture();

        // Run official minecraft:jungle_tree across deterministic seeds until we observe vines AND cocoa.
        let mut total_vines = 0usize;
        let mut total_cocoa = 0usize;
        let mut observed_hanging_vine = false;

        for seed in 1..=40i64 {
            let mut region = make_3x3_region(
                data,
                "minecraft:jungle",
                &[(60..=62, "minecraft:dirt"), (63..=63, "minecraft:grass_block")],
            );
            let (changed, _) = execute_configured_feature(
                data,
                &mut region,
                "minecraft:jungle_tree",
                Pos::new(8, 64, 8),
                seed * 997,
            )
            .expect("minecraft:jungle_tree must execute cleanly");
            assert!(changed > 20);

            let blocks = scan_box(data, &region, 2..=14, 64..=85, 2..=14);
            for (pos, st) in &blocks {
                if st.name == "minecraft:vine" {
                    total_vines += 1;
                    // Exactly one horizontal direction must be "true", pointing toward adjacent support OR matching vine above.
                    let active_dirs: Vec<Face> = TREE_VINES
                        .into_iter()
                        .filter(|f| st.properties.get(f.key()).map(String::as_str) == Some("true"))
                        .collect();
                    assert_eq!(
                        active_dirs.len(),
                        1,
                        "tree vine at {pos:?} must face exactly one direction, got {active_dirs:?}"
                    );
                    let dir_to_support = active_dirs[0];
                    let support_pos = dir_to_support.offset(*pos).unwrap();
                    let support_name = &data.state(region.state_at(support_pos).unwrap()).unwrap().name;
                    let attached_directly =
                        support_name == "minecraft:jungle_log" || support_name == "minecraft:jungle_leaves";
                    let above_pos = Face::Up.offset(*pos).unwrap();
                    let above_st = data.state(region.state_at(above_pos).unwrap()).unwrap();
                    let hanging_from_vine = above_st.name == "minecraft:vine"
                        && above_st.properties.get(dir_to_support.key()).map(String::as_str) == Some("true");
                    if hanging_from_vine && !attached_directly {
                        observed_hanging_vine = true;
                    }
                    assert!(
                        attached_directly || hanging_from_vine,
                        "vine at {pos:?} dir={dir_to_support:?} neither attached to log/leaf ({support_name}) nor hanging from matching vine ({:?})",
                        above_st.name
                    );
                } else if st.name == "minecraft:cocoa" {
                    total_cocoa += 1;
                    let facing = Face::parse(&st.properties["facing"]).expect("valid cocoa facing");
                    assert!(HORIZONTAL.contains(&facing));
                    let age = st.properties["age"].as_str();
                    assert!(matches!(age, "0" | "1" | "2"), "invalid cocoa age {age}");
                    // Cocoa facing points TOWARD the supporting jungle_log.
                    let log_pos = facing.offset(*pos).unwrap();
                    let log_id = region.state_at(log_pos).unwrap();
                    assert!(
                        data.in_tag(log_id, "minecraft:jungle_logs").unwrap(),
                        "cocoa at {pos:?} facing={facing:?} must attach to jungle_log, got {}",
                        data.state(log_id).unwrap().name
                    );
                }
            }
            if total_vines > 0 && total_cocoa > 0 && observed_hanging_vine {
                break;
            }
        }
        assert!(total_vines > 0, "jungle_tree must place directional vines");
        assert!(total_cocoa > 0, "jungle_tree must place directional cocoa");
        assert!(observed_hanging_vine, "leave_vine must place hanging downward vine extensions");

        // Negative guard: cocoa decorator on oak_log (not in minecraft:jungle_logs) must fail closed.
        let mut bad_region = make_3x3_region(data, "minecraft:forest", &[(63..=63, "minecraft:grass_block")]);
        let oak_log = data.default("minecraft:oak_log").unwrap();
        let mut tx = FeatureTxn::new(&mut bad_region, data);
        tx.write(Pos::new(8, 64, 8), oak_log).unwrap();
        let logs = BTreeSet::from([Pos::new(8, 64, 8)]);
        let leaves = BTreeSet::new();
        let mut r = FeatureRandom::from_seed(1);
        let cocoa_dec = vec![serde_json::json!({"type": "minecraft:cocoa", "probability": 1.0})];
        assert!(matches!(
            tree_decorators(&mut tx, &mut r, &cocoa_dec, &logs, &leaves),
            Err(FeatureError::Invalid(_))
        ));
    }

    #[test]
    fn wg3b2_atomic_double_plant_placement_and_rollback() {
        let (_, data) = official_fixture();

        let mut region = make_3x3_region(
            data,
            "minecraft:sunflower_plains",
            &[(62..=62, "minecraft:dirt"), (63..=63, "minecraft:grass_block")],
        );

        // 1. Valid placement of official minecraft:sunflower places lower + upper halves atomically.
        let p_ok = Pos::new(4, 64, 4);
        let (changed, _) =
            execute_configured_feature(data, &mut region, "minecraft:sunflower", p_ok, 55)
                .expect("sunflower on grass_block with open sky must succeed");
        assert_eq!(changed, 2);
        let lower = data.state(region.state_at(p_ok).unwrap()).unwrap();
        let upper = data.state(region.state_at(Pos::new(4, 65, 4)).unwrap()).unwrap();
        assert_eq!(lower.name, "minecraft:sunflower");
        assert_eq!(lower.properties["half"], "lower");
        assert_eq!(upper.name, "minecraft:sunflower");
        assert_eq!(upper.properties["half"], "upper");

        // 2. Blocked upper cell: fails closed and leaves lower cell untouched (atomic!).
        let p_blocked = Pos::new(8, 64, 8);
        let p_above = Pos::new(8, 65, 8);
        let stone = data.default("minecraft:stone").unwrap();
        {
            let mut tx = FeatureTxn::new(&mut region, data);
            tx.write(p_above, stone).unwrap();
            tx.commit().unwrap();
        }
        assert!(matches!(
            execute_configured_feature(data, &mut region, "minecraft:tall_grass", p_blocked, 56),
            Err(FeatureError::DeferredFeatureRule(_))
        ));
        assert_eq!(
            data.state(region.state_at(p_blocked).unwrap()).unwrap().name,
            "minecraft:air",
            "blocked double plant must not leave an orphan lower half"
        );
        assert_eq!(
            region.state_at(p_above).unwrap(),
            stone,
            "blocked upper stone must remain untouched"
        );

        // 3. Unsupported ground (stone below): skips cleanly with 0 changes.
        let p_stone = Pos::new(10, 64, 10);
        {
            let mut tx = FeatureTxn::new(&mut region, data);
            tx.write(Pos::new(10, 63, 10), stone).unwrap();
            tx.commit().unwrap();
        }
        let (skipped_changes, _) =
            execute_configured_feature(data, &mut region, "minecraft:sunflower", p_stone, 57)
                .expect("unsupported ground returns Ok((0, 0))");
        assert_eq!(skipped_changes, 0);
        assert_eq!(
            data.state(region.state_at(p_stone).unwrap()).unwrap().name,
            "minecraft:air"
        );
    }

    #[test]
    fn wg3b2_official_disk_clay_and_disk_sand_with_postprocess() {
        let (_, data) = official_fixture();

        // 1. Official minecraft:disk_clay over dirt (y=60..=64) with gravel cap at y=65..=66
        let mut clay_region = make_3x3_region(
            data,
            "minecraft:river",
            &[(60..=64, "minecraft:dirt"), (65..=66, "minecraft:gravel")],
        );
        let center = Pos::new(8, 63, 8);
        let (changed, post_count) =
            execute_configured_feature(data, &mut clay_region, "minecraft:disk_clay", center, 777)
                .expect("minecraft:disk_clay must execute cleanly");
        assert!(changed >= 15, "disk_clay must replace dirt inside disk, got {changed}");
        assert!(post_count > 0, "disk_clay must mark non-air blocks above disk for postprocessing");
        assert_eq!(clay_region.postprocessing().len(), post_count);

        // Verify center column replaced with clay in y=62..=64 (half_height=1), untouched at y=61 and outside max radius=3.
        for y in 62..=64 {
            assert_eq!(
                data.state(clay_region.state_at(Pos::new(8, y, 8)).unwrap()).unwrap().name,
                "minecraft:clay"
            );
        }
        assert_eq!(
            data.state(clay_region.state_at(Pos::new(8, 61, 8)).unwrap()).unwrap().name,
            "minecraft:dirt"
        );
        assert_eq!(
            data.state(clay_region.state_at(Pos::new(13, 63, 8)).unwrap()).unwrap().name,
            "minecraft:dirt"
        );
        assert!(clay_region.postprocessing().contains(&Pos::new(8, 65, 8)));

        // 2. Official minecraft:disk_sand exercises rule_based provider (sandstone over air, sand over solid).
        let mut sand_region = make_3x3_region(
            data,
            "minecraft:river",
            &[(61..=65, "minecraft:dirt")],
        );
        // Carve air directly beneath (8, 61, 8) at y=60 (already air from make_3x3_region!).
        let (sand_changed, _) = execute_configured_feature(
            data,
            &mut sand_region,
            "minecraft:disk_sand",
            Pos::new(8, 63, 8),
            778,
        )
        .expect("minecraft:disk_sand must execute cleanly");
        assert!(sand_changed >= 20);
        // At y=61, below is air (y=60), so rule_based provider places minecraft:sandstone!
        assert_eq!(
            data.state(sand_region.state_at(Pos::new(8, 61, 8)).unwrap()).unwrap().name,
            "minecraft:sandstone"
        );
        // At y=63, below is solid, so fallback places minecraft:sand!
        assert_eq!(
            data.state(sand_region.state_at(Pos::new(8, 63, 8)).unwrap()).unwrap().name,
            "minecraft:sand"
        );
    }

    #[test]
    fn wg3b2_official_scattered_ore_buried_and_air_exposure_discard() {
        let (_, data) = official_fixture();

        // 1. Buried inside solid netherrack volume -> official minecraft:ore_ancient_debris_large places ancient_debris.
        let mut buried_region = make_3x3_region(
            data,
            "minecraft:nether_wastes",
            &[(10..=40, "minecraft:netherrack")],
        );
        let mut total_placed = 0usize;
        for seed in 1..=16i64 {
            let (changed, _) = execute_configured_feature(
                data,
                &mut buried_region,
                "minecraft:ore_ancient_debris_large",
                Pos::new(8, 24, 8),
                seed * 131,
            )
            .expect("ore_ancient_debris_large buried must execute cleanly");
            total_placed += changed;
        }
        assert!(
            total_placed > 0,
            "buried ore_ancient_debris_large must replace base_stone_nether with ancient_debris"
        );
        let debris_count = scan_box(data, &buried_region, 0..=15, 16..=32, 0..=15)
            .into_iter()
            .filter(|(_, s)| s.name == "minecraft:ancient_debris")
            .count();
        assert_eq!(debris_count, total_placed);

        // 2. Single 1-block-thick netherrack sheet with air above & below -> discard_chance_on_air_exposure=1.0 discards ALL placements!
        let mut exposed_region = make_3x3_region(
            data,
            "minecraft:nether_wastes",
            &[(24..=24, "minecraft:netherrack")],
        );
        for seed in 1..=32i64 {
            let (changed, _) = execute_configured_feature(
                data,
                &mut exposed_region,
                "minecraft:ore_ancient_debris_large",
                Pos::new(8, 24, 8),
                seed * 131,
            )
            .expect("exposed ore_ancient_debris_large must execute cleanly");
            assert_eq!(
                changed, 0,
                "discard_chance_on_air_exposure=1.0 must discard air-exposed replacements"
            );
        }
    }

    #[test]
    fn wg3b4_official_fancy_oak_trunk_branches_and_clipping() {
        let (_, data) = official_fixture();

        let mut observed_sideways_branch = false;
        let mut observed_tall_canopy = false;
        for seed in 1..=24i64 {
            let mut region = make_3x3_region(
                data,
                "minecraft:forest",
                &[(60..=62, "minecraft:dirt"), (63..=63, "minecraft:grass_block")],
            );
            let (changed, _) = execute_configured_feature(
                data,
                &mut region,
                "minecraft:fancy_oak",
                Pos::new(8, 64, 8),
                seed * 313,
            )
            .expect("minecraft:fancy_oak must execute cleanly");
            assert!(
                changed > 25,
                "fancy_oak must place trunk, limbs, and canopy; got {changed}"
            );
            let below = data
                .state(region.state_at(Pos::new(8, 63, 8)).unwrap())
                .unwrap();
            assert_eq!(
                below.name, "minecraft:dirt",
                "fancy_oak must apply soil_beneath_tree under trunk origin"
            );

            let blocks = scan_box(data, &region, -4..=20, 64..=96, -4..=20);
            let logs: Vec<_> = blocks
                .iter()
                .filter(|(_, s)| s.name == "minecraft:oak_log")
                .collect();
            let leaves: Vec<_> = blocks
                .iter()
                .filter(|(_, s)| s.name == "minecraft:oak_leaves")
                .collect();
            assert!(logs.len() >= 4, "fancy_oak must place trunk logs");
            assert!(leaves.len() >= 20, "fancy_oak must place fancy foliage leaves");
            for (_, leaf) in &leaves {
                assert_eq!(
                    leaf.properties.get("persistent").map(String::as_str),
                    Some("false")
                );
                let dist: u8 = leaf.properties["distance"]
                    .parse()
                    .expect("numeric fancy_oak leaf distance");
                assert!((1..=7).contains(&dist));
            }
            if logs.iter().any(|(_, s)| {
                matches!(s.properties.get("axis").map(String::as_str), Some("x" | "z"))
            }) {
                observed_sideways_branch = true;
            }
            if logs.iter().any(|(p, _)| p.y >= 70) {
                observed_tall_canopy = true;
            }
            if observed_sideways_branch && observed_tall_canopy {
                break;
            }
        }
        assert!(
            observed_sideways_branch,
            "fancy_trunk_placer must emit sideways limb logs with x/z axis"
        );
        assert!(
            observed_tall_canopy,
            "fancy_oak with height_rand_a=11 must reach tall canopy heights"
        );

        // Fail-closed clearance clipping: stone ceiling at y=66 violates min_clipped_height=4 -> 0 changes.
        let mut blocked = make_3x3_region(
            data,
            "minecraft:forest",
            &[
                (62..=62, "minecraft:dirt"),
                (63..=63, "minecraft:grass_block"),
                (66..=66, "minecraft:stone"),
            ],
        );
        let (blocked_changes, _) = execute_configured_feature(
            data,
            &mut blocked,
            "minecraft:fancy_oak",
            Pos::new(8, 64, 8),
            999,
        )
        .expect("clipped fancy_oak returns Ok((0, 0))");
        assert_eq!(blocked_changes, 0);
        assert_eq!(
            data.state(blocked.state_at(Pos::new(8, 64, 8)).unwrap())
                .unwrap()
                .name,
            "minecraft:air"
        );
    }

    #[test]
    fn wg3b4_official_mangrove_upwards_trunk_can_grow_through_and_root_guard() {
        let (_, data) = official_fixture();

        // 1. Unmodified official minecraft:mangrove has mangrove_root_placer -> must fail closed with 0 writes.
        let mut raw_region = make_3x3_region(
            data,
            "minecraft:mangrove_swamp",
            &[(62..=64, "minecraft:mud")],
        );
        let raw_err = execute_configured_feature(
            data,
            &mut raw_region,
            "minecraft:mangrove",
            Pos::new(8, 64, 8),
            501,
        )
        .expect_err("unmodified minecraft:mangrove must defer root_placer");
        match raw_err {
            FeatureError::DeferredFeatureRule(msg) => {
                assert!(
                    msg.contains("root placer"),
                    "expected root placer error, got: {msg}"
                );
            }
            other => panic!("expected DeferredFeatureRule for mangrove root_placer, got {other:?}"),
        }
        assert_eq!(
            data.state(raw_region.state_at(Pos::new(8, 64, 8)).unwrap())
                .unwrap()
                .name,
            "minecraft:mud",
            "deferred mangrove must not mutate mud at origin"
        );

        // 2. Official mangrove upwards_branching_trunk_placer + random_spread_foliage_placer (root_placer & decorators stripped).
        let mut mangrove_cfg = data
            .configured("minecraft:mangrove")
            .expect("minecraft:mangrove JSON")
            .clone();
        let cfg_obj = mangrove_cfg.as_object_mut().expect("mangrove config object");
        let removed_root = cfg_obj.remove("root_placer");
        assert!(removed_root.is_some(), "official mangrove must have root_placer");
        cfg_obj.insert("decorators".to_owned(), serde_json::json!([]));

        let mut observed_branch = false;
        for seed in 1..=24i64 {
            let mut region = make_3x3_region(
                data,
                "minecraft:mangrove_swamp",
                &[(62..=64, "minecraft:mud")],
            );
            let mut r = FeatureRandom::from_seed(seed * 709);
            let mut tx = FeatureTxn::new(&mut region, data);
            let mut budget = AttemptBudget { remaining: 65_536 };
            let placed = configured_attempt(
                &mut tx,
                &mut r,
                &mangrove_cfg,
                Pos::new(8, 64, 8),
                &mut budget,
                0,
            )
            .expect("mangrove upwards_branching_trunk_placer must execute cleanly");
            assert!(placed);
            let (changed, _) = tx.commit().expect("mangrove commit");
            assert!(changed > 20, "mangrove must place trunk, branches, and leaves");

            // can_grow_through (#minecraft:mangrove_logs_can_grow_through) allows growing through mud at y=64,
            // while upwards_branching_trunk_placer does NOT call place_soil at y=63.
            assert_eq!(
                data.state(region.state_at(Pos::new(8, 64, 8)).unwrap())
                    .unwrap()
                    .name,
                "minecraft:mangrove_log",
                "upwards_branching_trunk_placer must grow through minecraft:mud"
            );
            assert_eq!(
                data.state(region.state_at(Pos::new(8, 63, 8)).unwrap())
                    .unwrap()
                    .name,
                "minecraft:mud",
                "upwards_branching_trunk_placer must not overwrite below-trunk block"
            );

            let blocks = scan_box(data, &region, 0..=16, 65..=85, 0..=16);
            let logs: Vec<_> = blocks
                .iter()
                .filter(|(_, s)| s.name == "minecraft:mangrove_log")
                .collect();
            let leaves: Vec<_> = blocks
                .iter()
                .filter(|(_, s)| s.name == "minecraft:mangrove_leaves")
                .collect();
            assert!(!logs.is_empty(), "mangrove must extend logs above origin");
            assert!(leaves.len() >= 15, "mangrove must place random_spread foliage");
            for (_, leaf) in &leaves {
                assert_eq!(
                    leaf.properties.get("persistent").map(String::as_str),
                    Some("false")
                );
                let dist: u8 = leaf.properties["distance"]
                    .parse()
                    .expect("numeric mangrove leaf distance");
                assert!((1..=7).contains(&dist));
            }
            if logs.iter().any(|(p, _)| p.x != 8 || p.z != 8) {
                observed_branch = true;
                break;
            }
        }
        assert!(
            observed_branch,
            "upwards_branching_trunk_placer must emit laterally offset upwards branch logs"
        );

        // 3. Negative clearance: stone (NOT in #minecraft:mangrove_logs_can_grow_through) blocks growth -> 0 writes.
        let mut stone_blocked = make_3x3_region(
            data,
            "minecraft:mangrove_swamp",
            &[(62..=64, "minecraft:mud"), (65..=65, "minecraft:stone")],
        );
        let mut r = FeatureRandom::from_seed(709);
        let mut tx = FeatureTxn::new(&mut stone_blocked, data);
        let mut budget = AttemptBudget { remaining: 65_536 };
        let placed = configured_attempt(
            &mut tx,
            &mut r,
            &mangrove_cfg,
            Pos::new(8, 64, 8),
            &mut budget,
            0,
        )
        .expect("blocked mangrove returns Ok(false)");
        assert!(!placed);
        let (changed, _) = tx.commit().expect("empty commit");
        assert_eq!(changed, 0);
        assert_eq!(
            data.state(stone_blocked.state_at(Pos::new(8, 64, 8)).unwrap())
                .unwrap()
                .name,
            "minecraft:mud"
        );
    }

    #[test]
    fn wg3b4_official_huge_red_and_brown_mushrooms() {
        let (_, data) = official_fixture();

        // 1. Official minecraft:huge_red_mushroom on mycelium
        let mut red_region = make_3x3_region(
            data,
            "minecraft:mushroom_fields",
            &[(62..=62, "minecraft:dirt"), (63..=63, "minecraft:mycelium")],
        );
        let (red_changed, _) = execute_configured_feature(
            data,
            &mut red_region,
            "minecraft:huge_red_mushroom",
            Pos::new(8, 64, 8),
            1201,
        )
        .expect("huge_red_mushroom must execute cleanly on mycelium");
        assert!(red_changed >= 40, "huge_red_mushroom must place stem and dome cap; got {red_changed}");

        let red_blocks = scan_box(data, &red_region, 4..=12, 64..=80, 4..=12);
        let red_stems: Vec<_> = red_blocks
            .iter()
            .filter(|(_, s)| s.name == "minecraft:mushroom_stem")
            .collect();
        let red_caps: Vec<_> = red_blocks
            .iter()
            .filter(|(_, s)| s.name == "minecraft:red_mushroom_block")
            .collect();
        let red_h = red_stems.len() as i32;
        assert!(
            matches!(red_h, 4 | 5 | 6 | 8 | 10 | 12),
            "unexpected huge_red_mushroom stem height {red_h}"
        );
        assert_eq!(red_caps.len(), 3 * 12 + 9, "radius=2 red mushroom dome has 3*12 side + 9 top cap blocks");
        let top_center = data
            .state(red_region.state_at(Pos::new(8, 64 + red_h, 8)).unwrap())
            .unwrap();
        assert_eq!(top_center.name, "minecraft:red_mushroom_block");
        assert_eq!(top_center.properties["up"], "true");
        assert_eq!(top_center.properties["down"], "false");
        assert_eq!(top_center.properties["north"], "false");
        assert_eq!(top_center.properties["south"], "false");
        assert_eq!(top_center.properties["east"], "false");
        assert_eq!(top_center.properties["west"], "false");
        let side_east = data
            .state(red_region.state_at(Pos::new(10, 64 + red_h - 2, 8)).unwrap())
            .unwrap();
        assert_eq!(side_east.name, "minecraft:red_mushroom_block");
        assert_eq!(side_east.properties["east"], "true");
        assert_eq!(side_east.properties["west"], "false");
        assert_eq!(side_east.properties["up"], "false");

        // Negative can_place_on: huge_red_mushroom on stone -> 0 writes.
        let mut red_stone = make_3x3_region(
            data,
            "minecraft:mushroom_fields",
            &[(63..=63, "minecraft:stone")],
        );
        let (stone_changed, _) = execute_configured_feature(
            data,
            &mut red_stone,
            "minecraft:huge_red_mushroom",
            Pos::new(8, 64, 8),
            1201,
        )
        .expect("huge_red_mushroom on stone returns Ok((0, 0))");
        assert_eq!(stone_changed, 0);

        // 2. Official minecraft:huge_brown_mushroom on mycelium (foliage_radius = 3 -> 45-block flat cap)
        let mut brown_region = make_3x3_region(
            data,
            "minecraft:mushroom_fields",
            &[(62..=62, "minecraft:dirt"), (63..=63, "minecraft:mycelium")],
        );
        let (brown_changed, _) = execute_configured_feature(
            data,
            &mut brown_region,
            "minecraft:huge_brown_mushroom",
            Pos::new(8, 64, 8),
            1202,
        )
        .expect("huge_brown_mushroom must execute cleanly on mycelium");
        assert!(brown_changed >= 49);

        let brown_blocks = scan_box(data, &brown_region, 4..=12, 64..=80, 4..=12);
        let brown_stems: Vec<_> = brown_blocks
            .iter()
            .filter(|(_, s)| s.name == "minecraft:mushroom_stem")
            .collect();
        let brown_caps: Vec<_> = brown_blocks
            .iter()
            .filter(|(_, s)| s.name == "minecraft:brown_mushroom_block")
            .collect();
        let brown_h = brown_stems.len() as i32;
        assert!(
            matches!(brown_h, 4 | 5 | 6 | 8 | 10 | 12),
            "unexpected huge_brown_mushroom stem height {brown_h}"
        );
        assert_eq!(brown_caps.len(), 45, "radius=3 brown mushroom flat cap must have 45 blocks");
        assert!(brown_caps.iter().all(|(p, _)| p.y == 64 + brown_h));
        for (dx, dz) in [(-3, -3), (-3, 3), (3, -3), (3, 3)] {
            assert_eq!(
                data.state(brown_region.state_at(Pos::new(8 + dx, 64 + brown_h, 8 + dz)).unwrap())
                    .unwrap()
                    .name,
                "minecraft:air",
                "brown mushroom cap corners must stay air"
            );
        }
        let brown_center = data
            .state(brown_region.state_at(Pos::new(8, 64 + brown_h, 8)).unwrap())
            .unwrap();
        assert_eq!(brown_center.properties["up"], "true");
        assert_eq!(brown_center.properties["down"], "false");
        assert_eq!(brown_center.properties["west"], "false");
        assert_eq!(brown_center.properties["east"], "false");
        assert_eq!(brown_center.properties["north"], "false");
        assert_eq!(brown_center.properties["south"], "false");
        let brown_west = data
            .state(brown_region.state_at(Pos::new(5, 64 + brown_h, 8)).unwrap())
            .unwrap();
        assert_eq!(brown_west.properties["west"], "true");
        assert_eq!(brown_west.properties["east"], "false");

        // Negative brown clearance: stone obstruction in y > 3 cap radius fails placement with 0 writes.
        let mut brown_blocked = make_3x3_region(
            data,
            "minecraft:mushroom_fields",
            &[(63..=63, "minecraft:mycelium")],
        );
        let stone = data.default("minecraft:stone").unwrap();
        {
            let mut tx = FeatureTxn::new(&mut brown_blocked, data);
            tx.write(Pos::new(11, 68, 8), stone).unwrap();
            tx.commit().unwrap();
        }
        let (blocked_changed, _) = execute_configured_feature(
            data,
            &mut brown_blocked,
            "minecraft:huge_brown_mushroom",
            Pos::new(8, 64, 8),
            1202,
        )
        .expect("blocked huge_brown_mushroom returns Ok((0, 0))");
        assert_eq!(blocked_changed, 0);
    }

    #[test]
    fn wg3b4_official_bamboo_stalk_podzol_and_guards() {
        let (_, data) = official_fixture();

        // 1. Official minecraft:bamboo_some_podzol (probability=0.2) -> stalk + podzol patch
        let mut observed_podzol = false;
        for seed in 1..=40i64 {
            let mut region = make_3x3_region(
                data,
                "minecraft:bamboo_jungle",
                &[(61..=62, "minecraft:dirt"), (63..=63, "minecraft:grass_block")],
            );
            let (changed, _) = execute_configured_feature(
                data,
                &mut region,
                "minecraft:bamboo_some_podzol",
                Pos::new(8, 64, 8),
                seed * 521,
            )
            .expect("bamboo_some_podzol must execute cleanly");
            assert!(changed >= 6, "bamboo must place stalk + tip; got {changed}");

            let mut top_y = 63;
            for y in 64..=85 {
                let st = data.state(region.state_at(Pos::new(8, y, 8)).unwrap()).unwrap();
                if st.name == "minecraft:bamboo" {
                    top_y = y;
                } else {
                    break;
                }
            }
            let stalk_len = top_y - 63;
            assert!(
                (6..=17).contains(&stalk_len),
                "bamboo stalk height+top must be in 6..=17, got {stalk_len}"
            );

            let tip = data.state(region.state_at(Pos::new(8, top_y, 8)).unwrap()).unwrap();
            let upper = data.state(region.state_at(Pos::new(8, top_y - 1, 8)).unwrap()).unwrap();
            let mid = data.state(region.state_at(Pos::new(8, top_y - 2, 8)).unwrap()).unwrap();
            let base = data.state(region.state_at(Pos::new(8, 64, 8)).unwrap()).unwrap();
            assert_eq!(tip.properties["leaves"], "large");
            assert_eq!(tip.properties["stage"], "1");
            assert_eq!(tip.properties["age"], "1");
            assert_eq!(upper.properties["leaves"], "large");
            assert_eq!(upper.properties["stage"], "0");
            assert_eq!(mid.properties["leaves"], "small");
            assert_eq!(mid.properties["stage"], "0");
            assert_eq!(base.properties["leaves"], "none");
            assert_eq!(base.properties["stage"], "0");

            let podzol_count = scan_box(data, &region, 4..=12, 63..=63, 4..=12)
                .into_iter()
                .filter(|(_, s)| s.name == "minecraft:podzol")
                .count();
            if podzol_count > 0 {
                observed_podzol = true;
                break;
            }
        }
        assert!(
            observed_podzol,
            "bamboo_some_podzol must convert nearby replaceable ground to podzol"
        );

        // 2. Official minecraft:bamboo_no_podzol (probability=0.0) -> stalk placed, zero podzol.
        let mut no_podzol = make_3x3_region(
            data,
            "minecraft:jungle",
            &[(63..=63, "minecraft:grass_block")],
        );
        let (no_podzol_changed, _) = execute_configured_feature(
            data,
            &mut no_podzol,
            "minecraft:bamboo_no_podzol",
            Pos::new(8, 64, 8),
            777,
        )
        .expect("bamboo_no_podzol must execute cleanly");
        assert!(no_podzol_changed >= 6);
        let podzol_blocks = scan_box(data, &no_podzol, 3..=13, 63..=63, 3..=13)
            .into_iter()
            .filter(|(_, s)| s.name == "minecraft:podzol")
            .count();
        assert_eq!(podzol_blocks, 0, "bamboo_no_podzol must never place podzol");

        // 3. Negative guards: unsupported stone ground AND non-air origin -> 0 changes.
        let mut stone_ground = make_3x3_region(
            data,
            "minecraft:jungle",
            &[(63..=63, "minecraft:stone")],
        );
        let (stone_changed, _) = execute_configured_feature(
            data,
            &mut stone_ground,
            "minecraft:bamboo_some_podzol",
            Pos::new(8, 64, 8),
            777,
        )
        .expect("bamboo over stone returns Ok((0, 0))");
        assert_eq!(stone_changed, 0);

        let mut blocked_origin = make_3x3_region(
            data,
            "minecraft:jungle",
            &[(63..=63, "minecraft:grass_block"), (64..=64, "minecraft:stone")],
        );
        let (blocked_changed, _) = execute_configured_feature(
            data,
            &mut blocked_origin,
            "minecraft:bamboo_some_podzol",
            Pos::new(8, 64, 8),
            777,
        )
        .expect("bamboo at non-air origin returns Ok((0, 0))");
        assert_eq!(blocked_changed, 0);
    }

    #[test]
    fn wg3b4_official_delta_feature_rim_contents_and_guards() {
        let (_, data) = official_fixture();

        // 1. Flat basalt floor (y=60..=63, air y>=64) -> delta places both lava contents and magma_block rim at y=63.
        let mut observed_rim_and_lava = false;
        for seed in 1..=20i64 {
            let mut region = make_3x3_region(
                data,
                "minecraft:basalt_deltas",
                &[(60..=63, "minecraft:basalt")],
            );
            let (changed, _) = execute_configured_feature(
                data,
                &mut region,
                "minecraft:delta",
                Pos::new(8, 63, 8),
                seed * 419,
            )
            .expect("minecraft:delta must execute cleanly on basalt floor");
            assert!(changed > 0, "delta on clear basalt floor must write blocks");

            let surface = scan_box(data, &region, -4..=20, 63..=63, -4..=20);
            let lava = surface.iter().filter(|(_, s)| s.name == "minecraft:lava").count();
            let magma = surface
                .iter()
                .filter(|(_, s)| s.name == "minecraft:magma_block")
                .count();
            // Delta writes strictly in the origin Y plane.
            let below_non_basalt = scan_box(data, &region, -4..=20, 62..=62, -4..=20)
                .into_iter()
                .filter(|(_, s)| s.name != "minecraft:basalt")
                .count();
            assert_eq!(below_non_basalt, 0, "delta must not modify y=62");
            let above_non_air = scan_box(data, &region, -4..=20, 64..=64, -4..=20).len();
            assert_eq!(above_non_air, 0, "delta must not write above y=63");

            if lava > 0 && magma > 0 {
                observed_rim_and_lava = true;
                break;
            }
        }
        assert!(
            observed_rim_and_lava,
            "minecraft:delta must emit both lava contents and magma_block rim"
        );

        // 2. Protected blocks (bedrock, nether_bricks) must never be overwritten by delta.
        let mut protected = make_3x3_region(
            data,
            "minecraft:basalt_deltas",
            &[(60..=63, "minecraft:basalt")],
        );
        let bedrock = data.default("minecraft:bedrock").unwrap();
        let nether_bricks = data.default("minecraft:nether_bricks").unwrap();
        {
            let mut tx = FeatureTxn::new(&mut protected, data);
            tx.write(Pos::new(8, 63, 8), bedrock).unwrap();
            tx.write(Pos::new(9, 63, 8), nether_bricks).unwrap();
            tx.commit().unwrap();
        }
        for seed in 1..=8i64 {
            let (changed, _) = execute_configured_feature(
                data,
                &mut protected,
                "minecraft:delta",
                Pos::new(8, 63, 8),
                seed * 97,
            )
            .expect("delta around protected blocks must succeed");
            assert!(changed > 0 || seed > 1);
            assert_eq!(protected.state_at(Pos::new(8, 63, 8)).unwrap(), bedrock);
            assert_eq!(protected.state_at(Pos::new(9, 63, 8)).unwrap(), nether_bricks);
        }

        // 3. Buried negative guard: y=62 has basalt above (not air) -> clear_delta false everywhere -> 0 changes.
        let mut buried = make_3x3_region(
            data,
            "minecraft:basalt_deltas",
            &[(60..=63, "minecraft:basalt")],
        );
        let (buried_changed, _) = execute_configured_feature(
            data,
            &mut buried,
            "minecraft:delta",
            Pos::new(8, 62, 8),
            419,
        )
        .expect("buried delta returns Ok((0, 0))");
        assert_eq!(buried_changed, 0);
    }

    #[test]
    fn wg3b4_official_ore_sin_bitset_deepslate_ocean_floor_and_exposure() {
        let (_, data) = official_fixture();

        // 1. Official minecraft:ore_iron in stone (y=20) + determinism check
        let mut stone_a = make_3x3_region(
            data,
            "minecraft:plains",
            &[(-16..=0, "minecraft:deepslate"), (1..=60, "minecraft:stone")],
        );
        let mut stone_b = make_3x3_region(
            data,
            "minecraft:plains",
            &[(-16..=0, "minecraft:deepslate"), (1..=60, "minecraft:stone")],
        );
        let (changed_a, _) = execute_configured_feature(
            data,
            &mut stone_a,
            "minecraft:ore_iron",
            Pos::new(8, 20, 8),
            8080,
        )
        .expect("ore_iron in stone must succeed");
        let (changed_b, _) = execute_configured_feature(
            data,
            &mut stone_b,
            "minecraft:ore_iron",
            Pos::new(8, 20, 8),
            8080,
        )
        .expect("deterministic repeat of ore_iron must succeed");
        assert!(changed_a > 0, "ore_iron must replace stone with iron_ore");
        assert_eq!(changed_a, changed_b);

        let iron_a: Vec<Pos> = scan_box(data, &stone_a, 0..=15, 10..=30, 0..=15)
            .into_iter()
            .filter(|(_, s)| s.name == "minecraft:iron_ore")
            .map(|(p, _)| p)
            .collect();
        let iron_b: Vec<Pos> = scan_box(data, &stone_b, 0..=15, 10..=30, 0..=15)
            .into_iter()
            .filter(|(_, s)| s.name == "minecraft:iron_ore")
            .map(|(p, _)| p)
            .collect();
        assert_eq!(iron_a.len(), changed_a);
        assert_eq!(iron_a, iron_b, "OreFeature 65536-sin / BitSet placement must be deterministic");

        // 2. Official minecraft:ore_iron in deepslate (y=-8) -> places minecraft:deepslate_iron_ore
        let (deep_changed, _) = execute_configured_feature(
            data,
            &mut stone_a,
            "minecraft:ore_iron",
            Pos::new(8, -8, 8),
            8081,
        )
        .expect("ore_iron in deepslate must succeed");
        assert!(deep_changed > 0, "ore_iron in deepslate must place deepslate_iron_ore");
        let deep_iron = scan_box(data, &stone_a, 0..=15, -16..=0, 0..=15)
            .into_iter()
            .filter(|(_, s)| s.name == "minecraft:deepslate_iron_ore")
            .count();
        assert_eq!(deep_iron, deep_changed);

        // 3. Above OCEAN_FLOOR guard: terrain ends at y=60, origin at y=90 -> 0 writes.
        let (sky_changed, _) = execute_configured_feature(
            data,
            &mut stone_a,
            "minecraft:ore_iron",
            Pos::new(8, 90, 8),
            8082,
        )
        .expect("ore_iron above ocean_floor returns Ok((0, 0))");
        assert_eq!(sky_changed, 0);

        // 4. Official minecraft:ore_diamond_buried (discard_chance_on_air_exposure=1.0)
        let mut buried_diamond = make_3x3_region(
            data,
            "minecraft:plains",
            &[(0..=40, "minecraft:stone")],
        );
        let mut total_diamonds = 0usize;
        for seed in 1..=12i64 {
            let (placed, _) = execute_configured_feature(
                data,
                &mut buried_diamond,
                "minecraft:ore_diamond_buried",
                Pos::new(8, 20, 8),
                seed * 211,
            )
            .expect("buried ore_diamond_buried must succeed");
            total_diamonds += placed;
        }
        assert!(total_diamonds > 0, "buried ore_diamond_buried must place diamond_ore");

        let mut exposed_diamond = make_3x3_region(
            data,
            "minecraft:plains",
            &[(20..=20, "minecraft:stone")],
        );
        for seed in 1..=24i64 {
            let (placed, _) = execute_configured_feature(
                data,
                &mut exposed_diamond,
                "minecraft:ore_diamond_buried",
                Pos::new(8, 20, 8),
                seed * 211,
            )
            .expect("exposed ore_diamond_buried returns Ok((0, 0))");
            assert_eq!(
                placed, 0,
                "ore_diamond_buried discard_chance_on_air_exposure=1.0 must discard air-exposed blocks"
            );
        }
    }

    #[test]
    fn wg3b4_official_aquatic_seagrass_tall_seagrass_and_sea_pickle() {
        let (_, data) = official_fixture();

        // 1. Official minecraft:seagrass_mid underwater -> observes both seagrass (1 block) & tall_seagrass (lower+upper).
        let mut observed_short = false;
        let mut observed_tall = false;
        for seed in 1..=30i64 {
            let mut region = make_3x3_region(
                data,
                "minecraft:warm_ocean",
                &[(50..=50, "minecraft:sand"), (51..=62, "minecraft:water")],
            );
            let (changed, _) = execute_configured_feature(
                data,
                &mut region,
                "minecraft:seagrass_mid",
                Pos::new(8, 51, 8),
                seed * 173,
            )
            .expect("seagrass_mid underwater on sand must succeed");
            let lower = data
                .state(region.state_at(Pos::new(8, 51, 8)).unwrap())
                .unwrap();
            if lower.name == "minecraft:seagrass" {
                assert_eq!(changed, 1);
                observed_short = true;
            } else if lower.name == "minecraft:tall_seagrass" {
                assert_eq!(changed, 2);
                assert_eq!(lower.properties["half"], "lower");
                let upper = data
                    .state(region.state_at(Pos::new(8, 52, 8)).unwrap())
                    .unwrap();
                assert_eq!(upper.name, "minecraft:tall_seagrass");
                assert_eq!(upper.properties["half"], "upper");
                observed_tall = true;
            } else {
                panic!("unexpected seagrass_mid block {}", lower.name);
            }
            if observed_short && observed_tall {
                break;
            }
        }
        assert!(observed_short, "seagrass_mid must select short minecraft:seagrass");
        assert!(observed_tall, "seagrass_mid must select 2-block minecraft:tall_seagrass");

        // 2. Negative support guard: magma_block is in #minecraft:cannot_support_seagrass -> 0 writes.
        let mut magma_floor = make_3x3_region(
            data,
            "minecraft:warm_ocean",
            &[(50..=50, "minecraft:magma_block"), (51..=62, "minecraft:water")],
        );
        for seed in 1..=12i64 {
            let (changed, _) = execute_configured_feature(
                data,
                &mut magma_floor,
                "minecraft:seagrass_tall",
                Pos::new(8, 51, 8),
                seed * 173,
            )
            .expect("seagrass over magma_block returns Ok((0, 0))");
            assert_eq!(changed, 0, "seagrass must not survive on magma_block");
        }

        // 3. Direct tall_seagrass with non-replaceable stone ceiling at y=52 -> 0 writes (no orphan lower half).
        let mut capped_water = make_3x3_region(
            data,
            "minecraft:warm_ocean",
            &[
                (50..=50, "minecraft:sand"),
                (51..=51, "minecraft:water"),
                (52..=52, "minecraft:stone"),
            ],
        );
        let tall_only = serde_json::json!({
            "type": "minecraft:simple_block",
            "to_place": {
                "id": "minecraft:tall_seagrass",
                "properties": {"half": "lower"}
            }
        });
        let mut r = FeatureRandom::from_seed(71);
        let mut tx = FeatureTxn::new(&mut capped_water, data);
        let mut budget = AttemptBudget { remaining: 65_536 };
        let placed = configured_attempt(
            &mut tx,
            &mut r,
            &tall_only,
            Pos::new(8, 51, 8),
            &mut budget,
            0,
        )
        .expect("capped tall_seagrass returns Ok(false)");
        assert!(!placed);
        let (capped_changed, _) = tx.commit().expect("empty commit");
        assert_eq!(capped_changed, 0);
        assert_eq!(
            data.state(capped_water.state_at(Pos::new(8, 51, 8)).unwrap())
                .unwrap()
                .name,
            "minecraft:water"
        );

        // 4. Official minecraft:sea_pickle on sturdy underwater sand -> waterlogged=true, pickles in 1..=4.
        let mut pickle_counts = BTreeSet::new();
        for seed in 1..=24i64 {
            let mut region = make_3x3_region(
                data,
                "minecraft:warm_ocean",
                &[(50..=50, "minecraft:sand"), (51..=62, "minecraft:water")],
            );
            let (changed, _) = execute_configured_feature(
                data,
                &mut region,
                "minecraft:sea_pickle",
                Pos::new(8, 51, 8),
                seed * 331,
            )
            .expect("sea_pickle on sturdy underwater sand must succeed");
            assert_eq!(changed, 1);
            let st = data
                .state(region.state_at(Pos::new(8, 51, 8)).unwrap())
                .unwrap();
            assert_eq!(st.name, "minecraft:sea_pickle");
            assert_eq!(st.properties["waterlogged"], "true");
            let count: u8 = st.properties["pickles"]
                .parse()
                .expect("numeric pickles property");
            assert!((1..=4).contains(&count));
            pickle_counts.insert(count);
        }
        assert!(
            pickle_counts.len() >= 2,
            "sea_pickle randomized_int must produce multiple pickle counts, got {pickle_counts:?}"
        );

        // 5. Fail-closed negative check: sea_pickle over non-sturdy water (missing UP collision face data) fails closed with 0 writes.
        let mut floating_pickle = make_3x3_region(
            data,
            "minecraft:warm_ocean",
            &[(50..=62, "minecraft:water")],
        );
        let err = execute_configured_feature(
            data,
            &mut floating_pickle,
            "minecraft:sea_pickle",
            Pos::new(8, 55, 8),
            331,
        )
        .expect_err("sea_pickle over water must fail closed");
        assert!(matches!(err, FeatureError::DeferredFeatureRule(_)));
        assert_eq!(
            data.state(floating_pickle.state_at(Pos::new(8, 55, 8)).unwrap())
                .unwrap()
                .name,
            "minecraft:water"
        );
    }

    #[test]
    fn wg3b4_stage_feature_be_tick_and_apply_extended_preimage_guards() {
        let (_, data) = official_fixture();

        // 1. Official end_gateway_return (with exit) AND end_gateway_delayed (no exit) must fail closed in stage_feature with 0 writes.
        for gateway_id in ["minecraft:end_gateway_return", "minecraft:end_gateway_delayed"] {
            let mut region = make_3x3_region(
                data,
                "minecraft:the_end",
                &[(60..=60, "minecraft:end_stone")],
            );
            let err = execute_configured_feature(
                data,
                &mut region,
                gateway_id,
                Pos::new(8, 64, 8),
                9001,
            )
            .expect_err("end_gateway must fail closed without native BE ownership");
            match err {
                FeatureError::DeferredFeatureRule(msg) => {
                    assert!(
                        msg.contains("native BE/tick/template ownership"),
                        "expected BE ownership guard for {gateway_id}, got: {msg}"
                    );
                }
                other => panic!("expected DeferredFeatureRule for {gateway_id}, got {other:?}"),
            }
            assert_eq!(
                data.state(region.state_at(Pos::new(8, 64, 8)).unwrap())
                    .unwrap()
                    .name,
                "minecraft:air",
                "{gateway_id} must not commit any blocks when BE guard rejects"
            );
        }

        // 2. Official monster_room must fail closed in stage_feature with 0 writes.
        let mut dungeon_region = make_3x3_region(
            data,
            "minecraft:plains",
            &[(60..=70, "minecraft:stone")],
        );
        let stone = data.default("minecraft:stone").unwrap();
        let air = data.default("minecraft:air").unwrap();
        let dungeon_err = execute_configured_feature(
            data,
            &mut dungeon_region,
            "minecraft:monster_room",
            Pos::new(8, 64, 8),
            9002,
        )
        .expect_err("monster_room must fail closed in Decoration mode");
        assert!(matches!(dungeon_err, FeatureError::DeferredFeatureRule(_)));
        assert_eq!(dungeon_region.state_at(Pos::new(8, 64, 8)).unwrap(), stone);

        // 3. Official spring_water in a valid 4-rock / 1-hole stone enclosure emits TickIntent -> fail closed with 0 writes.
        let mut spring_region = make_3x3_region(
            data,
            "minecraft:plains",
            &[(48..=52, "minecraft:stone")],
        );
        {
            let mut tx = FeatureTxn::new(&mut spring_region, data);
            tx.write(Pos::new(9, 50, 8), air).unwrap();
            tx.commit().unwrap();
        }
        let spring_err = execute_configured_feature(
            data,
            &mut spring_region,
            "minecraft:spring_water",
            Pos::new(8, 50, 8),
            9003,
        )
        .expect_err("spring_water with TickIntent must fail closed in stage_feature");
        match spring_err {
            FeatureError::DeferredFeatureRule(msg) => {
                assert!(
                    msg.contains("native BE/tick/template ownership"),
                    "expected tick ownership guard for spring_water, got: {msg}"
                );
            }
            other => panic!("expected DeferredFeatureRule for spring_water, got {other:?}"),
        }
        assert_eq!(
            spring_region.state_at(Pos::new(8, 50, 8)).unwrap(),
            stone,
            "rejected spring_water must leave stone untouched"
        );

        // 4. apply_extended stale preimage guard -> rejects with FeatureError::Invalid and stages 0 writes.
        let mut stale_region = make_3x3_region(
            data,
            "minecraft:plains",
            &[(64..=64, "minecraft:stone")],
        );
        let dirt = data.default("minecraft:dirt").unwrap();
        let stale_plan = crate::worldgen_features_ext::StagedFeaturePlan {
            completed: true,
            writes: vec![crate::worldgen_features_ext::ExtBlockWrite {
                pos: [8, 64, 8],
                before: air, // actual state is stone -> stale preimage!
                state_id: dirt,
                flags: 2,
            }],
            postprocess: BTreeSet::new(),
        };
        {
            let mut tx = FeatureTxn::new(&mut stale_region, data);
            let err = apply_extended(&mut tx, stale_plan)
                .expect_err("mismatched preimage must be rejected");
            assert!(matches!(err, FeatureError::Invalid(msg) if msg.contains("stale preimage")));
            assert!(tx.writes.is_empty());
        }
        assert_eq!(stale_region.state_at(Pos::new(8, 64, 8)).unwrap(), stone);

        // 5. apply_extended existing BlockEntity guard -> rejects with FeatureError::BlockEntity and leaves chunk untouched.
        let mut chunks = BTreeMap::new();
        for cx in -1..=1 {
            for cz in -1..=1 {
                let mut chunk = DecodedChunk::empty(cx, cz);
                chunk.set_block(8, 64, 8, stone);
                if (cx, cz) == (0, 0) {
                    chunk.block_entities.push(
                        arrow_protocol::packets::chunk::BlockEntityData {
                            local_x: 8,
                            y: 64,
                            local_z: 8,
                            block_entity_type: 0,
                            nbt: None,
                        },
                    );
                }
                chunks.insert((cx, cz), chunk);
            }
        }
        let mut be_region = DecorationRegion::new(chunks, 63).expect("valid region with BE");
        let be_plan = crate::worldgen_features_ext::StagedFeaturePlan {
            completed: true,
            writes: vec![crate::worldgen_features_ext::ExtBlockWrite {
                pos: [8, 64, 8],
                before: stone,
                state_id: dirt,
                flags: 2,
            }],
            postprocess: BTreeSet::new(),
        };
        {
            let mut tx = FeatureTxn::new(&mut be_region, data);
            let err = apply_extended(&mut tx, be_plan)
                .expect_err("writing onto existing block entity must be rejected");
            assert!(matches!(err, FeatureError::BlockEntity(p) if p == Pos::new(8, 64, 8)));
            assert!(tx.writes.is_empty());
        }
        assert_eq!(be_region.state_at(Pos::new(8, 64, 8)).unwrap(), stone);
    }

    #[test]
    fn s11n_worldgen_features_deterministic_bounds_and_replaceable_263() {
        let (_,data)=official_fixture();
        let make=||make_3x3_region(data,"minecraft:forest",&[(60..=62,"minecraft:dirt"),(63..=63,"minecraft:grass_block")]);
        let mut a=make();let mut b=make();
        // An oak at the chunk seam uses actual adjacent decoded chunks.
        let seed=101;let origin=Pos::new(15,64,8);
        let out_a=execute_configured_feature(data,&mut a,"minecraft:oak",origin,seed).unwrap();
        let out_b=execute_configured_feature(data,&mut b,"minecraft:oak",origin,seed).unwrap();
        assert!(out_a.0>20);assert_eq!(out_a,out_b);
        for x in 9..=22 {for y in 63..=85 {for z in 2..=14 {
            let p=Pos::new(x,y,z);assert_eq!(a.state_at(p).unwrap(),b.state_at(p).unwrap());
        }}}
        let mut blocked=make();
        let stone=data.default("minecraft:stone").unwrap();
        blocked.chunks.get_mut(&(0,0)).unwrap().set_block(15,64,8,stone);
        assert_eq!(execute_configured_feature(data,&mut blocked,"minecraft:oak",origin,seed).unwrap(),(0,0));
        assert_eq!(blocked.state_at(origin).unwrap(),stone);
        assert_eq!(execute_configured_feature(data,&mut blocked,"minecraft:oak",Pos::new(15,319,8),seed).unwrap(),(0,0));

        // Official Nether/End build height 0..256, noise generator 0..128.
        let mut bounded=DecorationRegion::with_height_context(
            BTreeMap::from([((0,0),DecodedChunk::empty(0,0))]),32,0..256,0..128).unwrap();
        let mut r=FeatureRandom::from_seed(99);
        let above=serde_json::json!({"above_bottom":0});
        let below=serde_json::json!({"below_top":0});
        assert_eq!(sample_height(&mut r,&above,&bounded,0).unwrap(),0);
        assert_eq!(sample_height(&mut r,&below,&bounded,0).unwrap(),127);
        assert!(bounded.state_at(Pos::new(0,-1,0)).is_err());
        assert!(bounded.state_at(Pos::new(0,256,0)).is_err());
        assert_eq!(bounded.state_at(Pos::new(0,255,0)).unwrap(),0);
        assert_eq!(execute_configured_feature(data,&mut bounded,"minecraft:end_island",Pos::new(8,256,8),99).unwrap(),(0,0));
        let missing_region=DecorationRegion::new(BTreeMap::from([((0,0),DecodedChunk::empty(0,0))]),63).unwrap();
        assert!(matches!(missing_region.state_at(Pos::new(16,64,8)),Err(FeatureError::MissingChunk((1,0)))));
        println!("S11N local deterministic oak writes={} seam=(15,8) blocked and top-bound writes=0, gen anchors 0..127 physical 0..255",out_a.0);
    }
}
