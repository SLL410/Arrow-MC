#![forbid(unsafe_code)]
//! Verified MC 26.3 feature attempt planner. Only explicitly supported feature
//! branches execute. All reads are owner-provided snapshots; missing context
//! fails closed, and a plan never represents a live world mutation or receipt.
//! Bytecode source: pinned inner server JAR SHA256 a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6.

use std::collections::{BTreeMap,BTreeSet};
use serde_json::Value;
use crate::{
    anvil::DecodedChunk,
    block_props::{BlockRotation,BlockMirror,resolve_block_state_id},
    worldgen::{WorldgenAssets,WorldgenRandom},
    worldgen_p1::{P1Box,TemplateTransform},
    types::{MIN_Y,MAX_Y_EXCLUSIVE},
};

type Pos=[i32;3];
const MAX_REGION_CHUNKS:usize=256;
const MAX_WRITES:usize=262_144;
const MAX_RECURSION:usize=32;
const MAX_PROVIDER_COUNT:usize=512;
const MASK:u64=(1u64<<48)-1;
const DIRECTIONS:[Pos;6]=[[0,-1,0],[0,1,0],[0,0,-1],[0,0,1],[-1,0,0],[1,0,0]];
const HORIZONTAL:[Pos;4]=[[0,0,-1],[1,0,0],[0,0,1],[-1,0,0]];

#[derive(Debug,Clone,PartialEq,Eq,thiserror::Error)]
pub enum ExtFeatureError{
    #[error("invalid feature data: {0}")] Invalid(String),
    #[error("unverified feature branch: {0}")] UnverifiedFeature(String),
    #[error("missing owner facts: {0}")] MissingContext(String),
    #[error("feature bounds or operation capacity")] Capacity,
    #[error("coordinate arithmetic overflow")] Overflow,
    #[error("stale or inconsistent owner snapshot")] Stale,
}
type R<T>=Result<T,ExtFeatureError>;
fn invalid(v:impl Into<String>)->ExtFeatureError{ExtFeatureError::Invalid(v.into())}
fn missing(v:impl Into<String>)->ExtFeatureError{ExtFeatureError::MissingContext(v.into())}
fn add(a:Pos,b:Pos)->R<Pos>{Ok([
    a[0].checked_add(b[0]).ok_or(ExtFeatureError::Overflow)?,
    a[1].checked_add(b[1]).ok_or(ExtFeatureError::Overflow)?,
    a[2].checked_add(b[2]).ok_or(ExtFeatureError::Overflow)?,
])}
fn mul(v:i32,n:i32)->R<i32>{v.checked_mul(n).ok_or(ExtFeatureError::Overflow)}
fn int(v:&Value)->R<i32>{v.as_i64().and_then(|n|i32::try_from(n).ok()).ok_or_else(||invalid("integer"))}
fn field<'a>(v:&'a Value,k:&str)->R<&'a Value>{v.get(k).ok_or_else(||invalid(format!("missing {k}")))}
fn text<'a>(v:&'a Value)->R<&'a str>{v.as_str().ok_or_else(||invalid("string"))}
fn array(v:&Value)->R<&[Value]>{let data=v.as_array().ok_or_else(||invalid("array"))?;if data.len()>MAX_PROVIDER_COUNT{return Err(ExtFeatureError::Capacity)}Ok(data)}
fn flag(v:&Value,k:&str,default:bool)->R<bool>{v.get(k).map_or(Ok(default),|x|x.as_bool().ok_or_else(||invalid(k)))}
fn opt_int(v:&Value,k:&str,d:i32)->R<i32>{v.get(k).map_or(Ok(d),int)}
fn pos(v:&Value)->R<Pos>{let a=array(v)?;if a.len()!=3{return Err(invalid("triplet"))}Ok([int(&a[0])?,int(&a[1])?,int(&a[2])?])}
fn probability(v:&Value)->R<f32>{let n=v.as_f64().ok_or_else(||invalid("probability"))?;if !(0.0..=1.0).contains(&n){return Err(invalid("probability range"))}Ok(n as f32)}
fn names(v:&Value)->R<Vec<String>>{if let Some(s)=v.as_str(){return Ok(vec![s.into()])}array(v)?.iter().map(|x|Ok(text(x)?.to_owned())).collect()}

/// Java WorldgenRandom wraps either a Legacy bit source or xoroshiro. Its inherited
/// BitRandomSource methods draw high bits with Java's rejection rule; they are NOT
/// the direct xoroshiro nextInt/Lemire or single-draw nextLong/nextDouble API.
#[derive(Debug,Clone)]
pub enum ExtFeatureRandom{Legacy{state:u64},WorldgenXoroshiro(WorldgenRandom)}
impl ExtFeatureRandom{
    pub fn legacy(seed:i64)->Self{Self::Legacy{state:(seed as u64^0x5deece66d)&MASK}}
    pub fn from_legacy_state(state:u64)->R<Self>{if state>MASK{return Err(invalid("legacy RNG state"))}Ok(Self::Legacy{state})}
    pub fn xoroshiro(random:WorldgenRandom)->Self{Self::WorldgenXoroshiro(random)}
    fn bits(&mut self,n:u32)->u32{match self{
        Self::Legacy{state}=>{*state=state.wrapping_mul(0x5deece66d).wrapping_add(11)&MASK;(*state>>(48-n)) as u32},
        Self::WorldgenXoroshiro(r)=>(r.next_long()>>(64-n)) as u32,
    }}
    pub fn bounded(&mut self,bound:u32)->R<u32>{
        if bound==0||bound>i32::MAX as u32{return Err(invalid("positive Java bound"))}
        if bound.is_power_of_two(){return Ok(((u64::from(bound)*u64::from(self.bits(31)))>>31) as u32)}
        // Java signed overflow test; no modulo-biased fallback.
        for _ in 0..1_048_576{let a=self.bits(31);let b=a%bound;
            if (a.wrapping_sub(b).wrapping_add(bound-1) as i32)>=0{return Ok(b)}}
        Err(ExtFeatureError::Capacity)
    }
    pub fn boolean(&mut self)->bool{self.bits(1)!=0}
    pub fn float(&mut self)->f32{self.bits(24) as f32*(1.0/16_777_216.0)}
    pub fn double(&mut self)->f64{let a=u64::from(self.bits(26));let b=u64::from(self.bits(27));((a<<27)|b) as f64*(1.0/9_007_199_254_740_992.0)}
    pub fn long(&mut self)->i64{let a=self.bits(32) as i32;let b=self.bits(32) as i32;(i64::from(a)<<32).wrapping_add(i64::from(b))}
    fn inclusive(&mut self,lo:i32,hi:i32)->R<i32>{let n=i64::from(hi)-i64::from(lo)+1;
        let n=u32::try_from(n).map_err(|_|ExtFeatureError::Overflow)?;lo.checked_add(self.bounded(n)? as i32).ok_or(ExtFeatureError::Overflow)}
}
#[derive(Clone,Copy,Debug,Eq,PartialEq)]
pub struct ExtStamp{pub world_epoch:u64,pub region_revision:u64,pub attempt_id:u64}
#[derive(Clone,Debug,Eq,PartialEq)]
pub struct FluidWitness{pub id:String,pub properties:BTreeMap<String,String>}
/// Exact native state facts, not collision-shape approximations. State-only facts
/// must be supplied for each encountered state; survival is position-specific.
#[derive(Clone,Debug,Eq,PartialEq)]
pub struct StateFacts{pub solid:bool,pub solid_render:bool,pub replaceable:bool,pub fluid:Option<FluidWitness>}
pub struct ExtRegion<'a>{
    pub stamp:ExtStamp,pub min_y:i32,pub max_y_exclusive:i32,
    pub chunks:BTreeMap<(i32,i32),&'a DecodedChunk>,
    pub writable_chunks:BTreeSet<(i32,i32)>,
    pub ocean_floor_wg:BTreeMap<(i32,i32),i32>,
    pub state_facts:BTreeMap<u32,StateFacts>,
    /// Exact canSurvive in the supplied unchanged neighborhood. Callers may not
    /// reuse this for a modified neighborhood without new facts.
    pub survival:BTreeMap<(Pos,u32),bool>,
}
impl ExtRegion<'_>{
    pub fn validate(&self)->R<()>{
        if self.stamp.world_epoch==0||self.stamp.attempt_id==0||self.min_y<MIN_Y||self.max_y_exclusive>MAX_Y_EXCLUSIVE
            ||self.min_y>=self.max_y_exclusive||self.chunks.len()>MAX_REGION_CHUNKS
            ||self.state_facts.len()>35_723||self.survival.len()>MAX_WRITES||self.ocean_floor_wg.len()>MAX_WRITES{
            return Err(ExtFeatureError::Stale);
        }
        for (id,chunk) in &self.chunks{if *id!=(chunk.chunk_x,chunk.chunk_z){return Err(ExtFeatureError::Stale)}}
        if self.writable_chunks.iter().any(|id|!self.chunks.contains_key(id)){return Err(missing("writable chunk snapshot"))}
        if self.ocean_floor_wg.values().any(|&y|y<self.min_y||y>self.max_y_exclusive){return Err(ExtFeatureError::Stale)}
        Ok(())
    }
    fn inside(&self,p:Pos)->bool{p[1]>=self.min_y&&p[1]<self.max_y_exclusive}
    fn writable(&self,p:Pos)->bool{self.inside(p)&&self.writable_chunks.contains(&(p[0].div_euclid(16),p[2].div_euclid(16)))}
    fn read(&self,p:Pos)->R<u32>{
        if !self.inside(p){return Err(missing(format!("outside witnessed build height: {p:?}")))}
        let c=self.chunks.get(&(p[0].div_euclid(16),p[2].div_euclid(16))).ok_or_else(||missing(format!("chunk for {p:?}")))?;
        Ok(c.get_block(p[0].rem_euclid(16) as usize,p[1],p[2].rem_euclid(16) as usize))
    }
}
#[derive(Clone,Debug,Eq,PartialEq)]
pub struct ExtBlockWrite{pub pos:Pos,pub before:u32,pub state_id:u32,pub flags:u8}
#[derive(Clone,Debug,Eq,PartialEq)]
pub struct ChestLootIntent{pub pos:Pos,pub loot_table:String,pub loot_seed:i64}
#[derive(Clone,Debug,Eq,PartialEq)]
pub struct SpawnerIntent{pub pos:Pos,pub entity_id:String}
#[derive(Clone,Debug,Eq,PartialEq)]
pub struct GatewayIntent{pub pos:Pos,pub exit:Pos,pub exact:bool}
#[derive(Clone,Debug,Eq,PartialEq)]
pub struct TickIntent{pub pos:Pos,pub id:String,pub fluid:bool,pub delay:i32}
#[derive(Clone,Debug)]
pub struct TemplateIntent{pub template_id:String,pub transform:TemplateTransform,pub bounds:P1Box,pub ignore_structure_and_air:bool}
#[derive(Clone,Debug,Eq,PartialEq)]
pub enum ChildLocator{Index(usize),True,False,Default}
#[derive(Clone,Debug,Eq,PartialEq)]
pub struct FeatureContinuation{pub configured_id:String,pub child:ChildLocator,pub placed_reference:Option<String>,pub origin:Pos}
#[derive(Clone,Debug,Eq,PartialEq)]
pub enum AttemptOutcome{Completed(bool),Deferred(FeatureContinuation)}
#[derive(Clone,Debug)]
pub struct ExtFeatureWritePlan{
    pub stamp:ExtStamp,pub chunk:(i32,i32),pub writes:Vec<ExtBlockWrite>,pub ordered_writes:Vec<ExtBlockWrite>,
    pub chest_loot:Vec<ChestLootIntent>,pub spawners:Vec<SpawnerIntent>,pub templates:Vec<TemplateIntent>,
    pub gateways:Vec<GatewayIntent>,pub ticks:Vec<TickIntent>,pub postprocess:Vec<Pos>,
}
#[derive(Clone,Debug)]
pub struct ExtFeatureAttempt{
    pub stamp:ExtStamp,pub outcome:AttemptOutcome,pub random_after:ExtFeatureRandom,
    min_y:i32,max_y:i32,writes:BTreeMap<Pos,ExtBlockWrite>,ordered:Vec<ExtBlockWrite>,
    chest:Vec<ChestLootIntent>,spawner:Vec<SpawnerIntent>,templates:Vec<TemplateIntent>,
    gateway:Vec<GatewayIntent>,ticks:Vec<TickIntent>,post:BTreeSet<Pos>,
}
impl ExtFeatureAttempt{
    pub fn clip(&self,cx:i32,cz:i32)->R<ExtFeatureWritePlan>{
        let start=[mul(cx,16)?,self.min_y,mul(cz,16)?];
        let clip=P1Box::half_open(start,add(start,[16,self.max_y-self.min_y,16])?).map_err(|e|invalid(e.to_string()))?;
        let templates=self.templates.iter().filter(|v|v.bounds.intersection(clip).is_some()).cloned().collect();
        Ok(ExtFeatureWritePlan{stamp:self.stamp,chunk:(cx,cz),writes:self.writes.values().filter(|v|clip.contains(v.pos)).cloned().collect(),
            ordered_writes:self.ordered.iter().filter(|v|clip.contains(v.pos)).cloned().collect(),
            chest_loot:self.chest.iter().filter(|v|clip.contains(v.pos)).cloned().collect(),spawners:self.spawner.iter().filter(|v|clip.contains(v.pos)).cloned().collect(),
            templates,gateways:self.gateway.iter().filter(|v|clip.contains(v.pos)).cloned().collect(),
            ticks:self.ticks.iter().filter(|v|clip.contains(v.pos)).cloned().collect(),postprocess:self.post.iter().copied().filter(|p|clip.contains(*p)).collect()})
    }
}

use crate::worldgen_features::{DecorationRegion,Pos as DecorationPos};
use crate::heightmap::HeightmapKind;
use crate::block_props::{official_block_physics_26_3,is_face_sturdy,SturdyFace263,SturdySupport263};

/// Concrete read source: external stamped snapshot or the already-open local
/// decoration transaction. Staged reads include all earlier nested writes.
enum FeatureInput<'a>{
    Witnessed(&'a ExtRegion<'a>),
    Decoration{
        chunks:&'a BTreeMap<(i32,i32),DecodedChunk>,
        staged:&'a BTreeMap<DecorationPos,u32>,
        min_y:i32,max_y:i32,
    },
}
impl FeatureInput<'_>{
    fn min_y(&self)->i32{match self{Self::Witnessed(r)=>r.min_y,Self::Decoration{min_y,..}=>*min_y}}
    fn max_y(&self)->i32{match self{Self::Witnessed(r)=>r.max_y_exclusive,Self::Decoration{max_y,..}=>*max_y}}
    fn inside(&self,p:Pos)->bool{(self.min_y()..self.max_y()).contains(&p[1])}
    fn read(&self,p:Pos)->R<u32>{
        if !self.inside(p){return Err(missing(format!("outside feature height {p:?}")))}
        match self{
            Self::Witnessed(r)=>r.read(p),
            Self::Decoration{chunks,staged,..}=>{
                if let Some(id)=staged.get(&DecorationPos::new(p[0],p[1],p[2])){return Ok(*id)}
                let chunk=chunks.get(&(p[0].div_euclid(16),p[2].div_euclid(16))).ok_or_else(||missing(format!("generated chunk {p:?}")))?;
                Ok(chunk.get_block(p[0].rem_euclid(16) as usize,p[1],p[2].rem_euclid(16) as usize))
            }
        }
    }
    fn writable(&self,p:Pos)->R<bool>{
        if !self.inside(p){return Ok(false)}
        match self{
            Self::Witnessed(r)=>Ok(r.writable(p)),
            Self::Decoration{chunks,..}=>{
                if !chunks.contains_key(&(p[0].div_euclid(16),p[2].div_euclid(16))){return Err(missing(format!("missing local write chunk {p:?}")))}
                Ok(true)
            }
        }
    }
    fn facts(&self,s:u32)->R<&StateFacts>{
        match self{
            Self::Witnessed(r)=>r.state_facts.get(&s).ok_or_else(||missing(format!("native state facts {s}"))),
            Self::Decoration{..}=>Err(missing(format!("BlockState.isSolid/legacySolid is not present in pinned LUT ({s})")))
        }
    }
}

struct Builder<'a>{assets:&'a WorldgenAssets,input:FeatureInput<'a>,random:ExtFeatureRandom,
    writes:BTreeMap<Pos,ExtBlockWrite>,ordered:Vec<ExtBlockWrite>,chest:Vec<ChestLootIntent>,spawner:Vec<SpawnerIntent>,
    templates:Vec<TemplateIntent>,gateway:Vec<GatewayIntent>,ticks:Vec<TickIntent>,post:BTreeSet<Pos>}
impl<'a> Builder<'a>{
    fn new(assets:&'a WorldgenAssets,region:&'a ExtRegion<'a>,random:ExtFeatureRandom)->R<Self>{
        region.validate()?;Ok(Self::with_input(assets,FeatureInput::Witnessed(region),random))
    }
    fn with_input(assets:&'a WorldgenAssets,input:FeatureInput<'a>,random:ExtFeatureRandom)->Self{
        Self{assets,input,random,writes:BTreeMap::new(),ordered:Vec::new(),chest:Vec::new(),spawner:Vec::new(),
            templates:Vec::new(),gateway:Vec::new(),ticks:Vec::new(),post:BTreeSet::new()}
    }
    fn state(&self,p:Pos)->R<u32>{if let Some(v)=self.writes.get(&p){Ok(v.state_id)}else{let s=self.input.read(p)?;self.name(s)?;Ok(s)}}
    fn name(&self,s:u32)->R<&str>{self.assets.transforms.describe(s).map(|d|d.name.as_str()).ok_or_else(||invalid(format!("state id {s}")))}
    fn air_state(&self,s:u32)->R<bool>{Ok(matches!(self.name(s)?,"minecraft:air"|"minecraft:cave_air"|"minecraft:void_air"))}
    fn air(&self,p:Pos)->R<bool>{self.air_state(self.state(p)?)}
    fn facts(&self,s:u32)->R<&StateFacts>{self.input.facts(s)}
    fn solid(&self,p:Pos)->R<bool>{Ok(self.facts(self.state(p)?)?.solid)}
    fn solid_render(&self,p:Pos)->R<bool>{let s=self.state(p)?; if let FeatureInput::Witnessed(_)=self.input{return Ok(self.facts(s)?.solid_render)} crate::block_props::official_26_3::official_block_props_26_3(s as usize).map(|v|v.is_solid_render()).ok_or_else(||invalid("solid render state"))}

    fn fluid(&self,s:u32)->R<Option<FluidWitness>>{
        if let FeatureInput::Witnessed(_)=self.input{return Ok(self.input.facts(s)?.fluid.clone())}
        let features=official_block_physics_26_3(s).ok_or_else(||invalid("unknown official physics state"))?;
        if !features.has_fluid(){return Ok(None)}
        let state=self.assets.transforms.describe(s).ok_or_else(||invalid("fluid state"))?;
        let name=state.name.as_str();
        let source=|name:&str|Some(FluidWitness{id:name.into(),properties:BTreeMap::from([("falling".into(),"false".into())])});
        // Pinned LiquidBlock stateCache maps level 0 to Source(false),
        // 1..7 to Flowing(8-level,false), >=8 to Flowing(8,true).
        if matches!(name,"minecraft:water"|"minecraft:lava"){
            let level=state.properties.get("level").and_then(|n|n.parse::<u8>().ok()).ok_or_else(||invalid("liquid level"))?;
            if level==0{return Ok(source(name))}
            if level>15{return Err(invalid("liquid level domain"))}
            let id=if name=="minecraft:water"{"minecraft:flowing_water"}else{"minecraft:flowing_lava"};
            return Ok(Some(FluidWitness{id:id.into(),properties:BTreeMap::from([
                ("falling".into(),(level>=8).to_string()),("level".into(),if level>=8{"8".into()}else{(8-level).to_string()})])}))
        }
        if features.is_waterlogged()||matches!(name,"minecraft:seagrass"|"minecraft:tall_seagrass"|"minecraft:kelp"|"minecraft:kelp_plant"|"minecraft:bubble_column"){
            if features.has_water(){return Ok(source("minecraft:water"))}
        }
        Err(missing(format!("exact FluidState for {name}")))
    }
    fn replaceable(&self,s:u32)->R<bool>{
        if let FeatureInput::Witnessed(_)=self.input{return Ok(self.input.facts(s)?.replaceable)}
        official_block_physics_26_3(s).map(|v|v.is_replaceable()).ok_or_else(||invalid("replaceable state"))
    }
    fn ocean_floor(&self,x:i32,z:i32)->R<i32>{
        if let FeatureInput::Witnessed(r)=self.input{return r.ocean_floor_wg.get(&(x,z)).copied().ok_or_else(||missing(format!("OCEAN_FLOOR_WG ({x},{z})")))}
        for y in (self.input.min_y()..self.input.max_y()).rev(){
            let id=self.state([x,y,z])?;
            if HeightmapKind::OceanFloor.matches_state(id).ok_or_else(||invalid("heightmap state"))?{return Ok(y+1)}
        }
        Ok(self.input.min_y())
    }
    fn aquatic_survives(&self,p:Pos,s:u32)->R<bool>{
        if let FeatureInput::Witnessed(r)=self.input{
            if !self.writes.is_empty(){return Err(missing("updated native survival neighborhood"))}
            return r.survival.get(&(p,s)).copied().ok_or_else(||missing(format!("native canSurvive {p:?}/{s}")))
        }
        let name=self.name(s)?;let below=self.state(add(p,[0,-1,0])?)?;
        if name=="minecraft:tall_seagrass"{
            let state=self.assets.transforms.describe(s).ok_or_else(||invalid("tall seagrass state"))?;
            if state.properties.get("half").is_some_and(|v|v=="upper"){
                return Ok(self.assets.transforms.describe(below).is_some_and(|v|v.name==name&&v.properties.get("half").is_some_and(|h|h=="lower")))
            }
        }
        let sturdy=is_face_sturdy(below,SturdyFace263::Up,SturdySupport263::Full);
        if name=="minecraft:sea_pickle"{
            // Native uses nonempty collision UP face OR sturdy UP. The LUT
            // proves positive sturdy or cached FULL collision only. Missing
            // face-shape data is not a false survival outcome.
            if sturdy==Some(true){return Ok(true)}
            let facts=official_block_physics_26_3(below).ok_or_else(||invalid("pickle floor"))?;
            if facts.has_cached_support()&&facts.full_collision_in_empty_context(){return Ok(true)}
            return Err(missing(format!("SeaPickle UP collision face {below}")))
        }
        if !sturdy.ok_or_else(||missing(format!("dynamic seagrass support {below}")))?||self.tag("minecraft:cannot_support_seagrass",below)?{return Ok(false)}
        if name=="minecraft:tall_seagrass"{
            let fluid=self.fluid(self.state(p)?)?;
            return Ok(fluid.is_some_and(|v|v.id=="minecraft:water"||(v.id=="minecraft:flowing_water"&&v.properties.get("level").is_some_and(|n|n=="8"))))
        }
        Ok(true)
    }

    fn default_state(&self,name:&str)->R<u32>{let s=resolve_block_state_id(name,&[]).ok_or_else(||invalid(format!("block {name}")))?;
        if self.name(s)?!=name{return Err(invalid(format!("noncanonical block {name}")))}Ok(s)}
    fn property(&self,s:u32,k:&str,v:&str)->R<u32>{let mut desc=self.assets.transforms.describe(s).ok_or_else(||invalid("state"))?.clone();
        if !desc.properties.contains_key(k){return Err(invalid(format!("property {k}")))}
        desc.properties.insert(k.into(),v.into());self.assets.transforms.resolve_exact(&desc).ok_or_else(||invalid("exact state property"))}
    fn config_state(&self,v:&Value)->R<u32>{
        if let Some(name)=v.as_str(){return self.default_state(name)}
        let mut s=self.default_state(text(field(v,"id")?)?)?;
        if let Some(props)=v.get("properties"){
            let props=props.as_object().ok_or_else(||invalid("state properties"))?;
            let mut d=self.assets.transforms.describe(s).ok_or_else(||invalid("state"))?.clone();
            for (k,val) in props{if !d.properties.contains_key(k){return Err(invalid(format!("property {k}")))}
                d.properties.insert(k.clone(),text(val)?.into());}
            s=self.assets.transforms.resolve_exact(&d).ok_or_else(||invalid("exact configured state"))?;
        }Ok(s)
    }
    fn write(&mut self,p:Pos,s:u32,flags:u8)->R<()>{
        if !self.input.writable(p)?{return Err(missing(format!("native write permission at {p:?}")))}
        self.name(s)?;if self.ordered.len()>=MAX_WRITES{return Err(ExtFeatureError::Capacity)}
        let old=self.state(p)?;let before=self.writes.get(&p).map_or(old,|w|w.before);
        self.ordered.push(ExtBlockWrite{pos:p,before:old,state_id:s,flags});
        self.writes.insert(p,ExtBlockWrite{pos:p,before,state_id:s,flags});Ok(())
    }
    fn tag(&self,name:&str,s:u32)->R<bool>{let tag=self.assets.block_tags.get(name.trim_start_matches('#')).ok_or_else(||invalid(format!("unknown tag {name}")))?;
        Ok(tag.contains(self.name(s)?))}
    fn holder_blocks(&self,v:&Value,s:u32)->R<bool>{
        for n in names(v)?{if let Some(t)=n.strip_prefix('#'){if self.tag(t,s)?{return Ok(true)}}else if self.name(s)?==n{return Ok(true)}}Ok(false)
    }
    fn safe_write(&mut self,p:Pos,s:u32)->R<bool>{if self.tag("minecraft:features_cannot_replace",self.state(p)?)?{return Ok(false)}
        self.write(p,s,2)?;Ok(true)}
    fn finish(self,stamp:ExtStamp,outcome:AttemptOutcome)->ExtFeatureAttempt{ExtFeatureAttempt{stamp,outcome,random_after:self.random,
        min_y:self.input.min_y(),max_y:self.input.max_y(),writes:self.writes,ordered:self.ordered,chest:self.chest,
        spawner:self.spawner,templates:self.templates,gateway:self.gateway,ticks:self.ticks,post:self.post}}
}

impl Builder<'_>{
    fn registry(&self,name:&str,id:&str)->R<&Value>{
        self.assets.registries.get(name).and_then(|r|r.get(id)).ok_or_else(||invalid(format!("unknown {name} {id}")))
    }
    fn int_provider(&mut self,v:&Value,depth:usize)->R<i32>{
        if depth>MAX_RECURSION{return Err(ExtFeatureError::Capacity)}
        if v.is_i64(){return int(v)}
        let t=text(field(v,"type")?)?;
        if t=="minecraft:uniform"{return self.random.inclusive(int(field(v,"min_inclusive")?)?,int(field(v,"max_inclusive")?)?)}
        if t=="minecraft:biased_to_bottom"{
            let lo=int(field(v,"min_inclusive")?)?;let hi=int(field(v,"max_inclusive")?)?;
            let upper=self.random.inclusive(0,hi.checked_sub(lo).ok_or(ExtFeatureError::Overflow)?)?;
            return lo.checked_add(self.random.inclusive(0,upper)?).ok_or(ExtFeatureError::Overflow)
        }
        if t=="minecraft:weighted_list"{
            let a=array(field(v,"distribution")?)?;let i=self.weighted_index(a)?.ok_or_else(||invalid("empty int distribution"))?;
            return self.int_provider(field(&a[i],"data")?,depth+1)
        }
        Err(ExtFeatureError::UnverifiedFeature(format!("int provider {t}")))
    }
    fn weighted_index(&mut self,a:&[Value])->R<Option<usize>>{
        let mut total=0u32;
        for row in a{let w=u32::try_from(int(field(row,"weight")?)?).map_err(|_|invalid("negative weight"))?;
            total=total.checked_add(w).ok_or(ExtFeatureError::Overflow)?;}
        if total==0{return Ok(None)}
        let mut n=self.random.bounded(total)?;
        for (i,row) in a.iter().enumerate(){let w=u32::try_from(int(field(row,"weight")?)?).map_err(|_|invalid("negative weight"))?;
            if n<w{return Ok(Some(i))}n-=w;}
        Err(invalid("weighted selection invariant"))
    }
    fn predicate(&self,v:&Value,p:Pos,depth:usize)->R<bool>{
        if depth>MAX_RECURSION{return Err(ExtFeatureError::Capacity)}
        let t=text(field(v,"type")?)?;
        if t=="minecraft:any_of"{for a in array(field(v,"predicates")?)?{if self.predicate(a,p,depth+1)?{return Ok(true)}}return Ok(false)}
        if t=="minecraft:all_of"{for a in array(field(v,"predicates")?)?{if !self.predicate(a,p,depth+1)?{return Ok(false)}}return Ok(true)}
        if t=="minecraft:not"{return Ok(!self.predicate(field(v,"predicate")?,p,depth+1)?)}
        let p=add(p,v.get("offset").map_or(Ok([0;3]),pos)?)?;
        if t=="minecraft:matching_blocks"{return self.holder_blocks(field(v,"blocks")?,self.state(p)?)}
        if t=="minecraft:matching_block_tag"{return self.tag(text(field(v,"tag")?)?,self.state(p)?)}
        if t=="minecraft:solid"{return self.solid(p)}
        if t=="minecraft:matching_fluids"{
            let s=self.state(p)?;let fluid=self.fluid(s)?;let f=fluid.as_ref().map_or("minecraft:empty",|v|v.id.as_str());
            return Ok(names(field(v,"fluids")?)?.iter().any(|n|n==f))
        }
        Err(ExtFeatureError::UnverifiedFeature(format!("block predicate {t}")))
    }
    fn provider(&mut self,v:&Value,p:Pos,depth:usize)->R<Option<u32>>{
        if depth>MAX_RECURSION{return Err(ExtFeatureError::Capacity)}
        if let Some(id)=v.as_str(){
            let value=self.registry("block_state_provider",id)?.clone();
            return self.provider(&value,p,depth+1)
        }
        if v.get("type").is_none(){return Ok(Some(self.config_state(v)?))}
        let t=text(field(v,"type")?)?;
        if t=="minecraft:simple_state_provider"{return Ok(Some(self.config_state(field(v,"state")?)?))}
        if t=="minecraft:rule_based"{
            for rule in array(field(v,"rules")?)?{
                if self.predicate(field(rule,"if_true")?,p,depth+1)?{
                    // RuleBasedStateProvider calls getState on selected holder.
                    let result=self.provider(field(rule,"then")?,p,depth+1)?;
                    return Ok(Some(match result{Some(s)=>s,None=>self.state(p)?}))
                }
            }
            if let Some(fallback)=v.get("fallback"){
                let result=self.provider(fallback,p,depth+1)?;
                return Ok(Some(match result{Some(s)=>s,None=>self.state(p)?}))
            }
            return Ok(None)
        }
        if t=="minecraft:weighted"{
            let a=array(field(v,"entries")?)?;let i=self.weighted_index(a)?.ok_or_else(||invalid("empty weighted state provider"))?;
            return Ok(Some(self.config_state(field(&a[i],"data")?)?))
        }
        if t=="minecraft:randomized_int"{
            let source=self.provider(field(v,"source")?,p,depth+1)?;
            let s=match source{Some(s)=>s,None=>self.state(p)?};let property=text(field(v,"property")?)?;
            let desc=self.assets.transforms.describe(s).ok_or_else(||invalid("state"))?;
            if !desc.properties.contains_key(property){return Ok(Some(s))}
            let n=self.int_provider(field(v,"values")?,depth+1)?;
            return Ok(Some(self.property(s,property,&n.to_string())?))
        }
        Err(ExtFeatureError::UnverifiedFeature(format!("block state provider {t}")))
    }
    fn rule_test(&self,v:&Value,p:Pos,state:u32,depth:usize)->R<bool>{
        if depth>MAX_RECURSION{return Err(ExtFeatureError::Capacity)}
        let t=text(field(v,"predicate_type")?)?;
        if t=="minecraft:block_match"{return Ok(self.name(state)?==text(field(v,"block")?)?)}
        if t=="minecraft:tag_match"{return self.tag(text(field(v,"tag")?)?,state)}
        if t=="minecraft:height_match"{return Ok((int(field(v,"min_inclusive")?)?..=int(field(v,"max_inclusive")?)?).contains(&p[1]))}
        if t=="minecraft:not"{return Ok(!self.rule_test(field(v,"rule")?,p,state,depth+1)?)}
        if t=="minecraft:all_of"{for a in array(field(v,"rules")?)?{if !self.rule_test(a,p,state,depth+1)?{return Ok(false)}}return Ok(true)}
        if t=="minecraft:any_of"{for a in array(field(v,"rules")?)?{if self.rule_test(a,p,state,depth+1)?{return Ok(true)}}return Ok(false)}
        Err(ExtFeatureError::UnverifiedFeature(format!("ore rule {t}")))
    }
    fn replace_ore(&mut self,p:Pos,targets:&[Value],discard:f32,flags:u8)->R<bool>{
        // LevelHeightAccessor outside build height is known, unlike a
        // missing chunk. No ore write may escape this physical region.
        if !self.input.inside(p){return Ok(false)}
        let state=self.state(p)?;
        for target in targets{
            if !self.rule_test(field(target,"target")?,p,state,0)?{continue}
            let skip=discard<=0.0||(discard<1.0&&self.random.float()>=discard);
            if !skip{
                let mut adjacent=false;
                for d in DIRECTIONS{
                    let neighbor=add(p,d)?;
                    if !self.input.inside(neighbor)||self.air(neighbor)?{adjacent=true;break}
                }
                if adjacent{continue}
            }
            let s=self.config_state(field(target,"state")?)?;
            self.write(p,s,flags)?;return Ok(true)
        }Ok(false)
    }
    fn ore(&mut self,v:&Value,origin:Pos,scattered:bool)->R<bool>{
        let size=int(field(v,"size")?)?;
        if !(0..=64).contains(&size){return Err(invalid("ore size range"))}
        let discard=probability(field(v,"discard_chance_on_air_exposure")?)?;
        let targets=array(field(v,"targets")?)?;
        if scattered{
            let n=self.random.bounded((size+1) as u32)?;
            for i in 0..n{
                let d=i.min(7) as f32;let mut offset=[0;3];
                for x in &mut offset{let n=(self.random.float()-self.random.float())*d;*x=(f64::from(n)+0.5).floor() as i32;}
                self.replace_ore(add(origin,offset)?,targets,discard,2)?;
            }
            // Java returns true even for zero attempts / no successful replacement.
            return Ok(true)
        }
        let angle=self.random.float()*std::f32::consts::PI;
        let width=size as f32/8.0;
        let pad=((size as f32/16.0*2.0+1.0)/2.0).ceil() as i32;
        let (a,b)=(f64::from(angle).sin()*f64::from(width),f64::from(angle).cos()*f64::from(width));
        let x1=f64::from(origin[0])+a;let x2=f64::from(origin[0])-a;
        let z1=f64::from(origin[2])+b;let z2=f64::from(origin[2])-b;
        let y1=f64::from(add(origin,[0,self.random.bounded(3)? as i32-2,0])?[1]);
        let y2=f64::from(add(origin,[0,self.random.bounded(3)? as i32-2,0])?[1]);
        let distance=width.ceil() as i32+pad;let base=add(origin,[-distance,-2-pad,-distance])?;
        let w=2*distance;let h=2*(2+pad);
        let end=add(base,[w,h,w])?;
        let mut below=false;
        'height:for x in base[0]..=end[0]{for z in base[2]..=end[2]{
            let level=self.ocean_floor(x,z)?;
            if base[1]<=level{below=true;break 'height}
        }}
        if !below{return Ok(false)}
        let mut spheres=Vec::new();
        for i in 0..size{
            let t=i as f32/size as f32;let u=f64::from(t);
            let center=[x1+u*(x2-x1),y1+u*(y2-y1),z1+u*(z2-z1)];
            let delta=self.random.double()*f64::from(size)/16.0;
            // Mth.sin uses a 65536-entry float table indexed from a double.
            let alpha=f64::from(std::f32::consts::PI*t);
            let index=((alpha*10430.378350470453) as i64 & 65535) as f64;
            let sine=(index/10430.378350470453).sin() as f32;
            let radius=(f64::from(sine+1.0)*delta+1.0)/2.0;
            spheres.push((center,radius));
        }
        for i in 0..spheres.len().saturating_sub(1){
            if spheres[i].1<=0.0{continue}
            for j in i+1..spheres.len(){
                if spheres[j].1<=0.0{continue}
                let d=spheres[i].1-spheres[j].1;
                let dx=spheres[i].0[0]-spheres[j].0[0];let dy=spheres[i].0[1]-spheres[j].0[1];let dz=spheres[i].0[2]-spheres[j].0[2];
                if d*d>dx*dx+dy*dy+dz*dz{if d>0.0{spheres[j].1=-1.0}else{spheres[i].1=-1.0}}
            }
        }
        // Native BitSet index uses X + Y*w + Z*w*h; do not replace with an ordering
        // that changes target de-duplication/draw order at inclusive edges.
        let mut seen=BTreeSet::new();let mut replaced=false;
        for (p,r) in spheres{
            if r<0.0{continue}
            let lo=std::array::from_fn::<_,3,_>(|i|(p[i]-r).floor() as i32).map(|v|v);
            let lo=[lo[0].max(base[0]),lo[1].max(base[1]),lo[2].max(base[2])];
            let hi=std::array::from_fn::<_,3,_>(|i|((p[i]+r).floor() as i32).max(lo[i]));
            for x in lo[0]..=hi[0]{let dx=(f64::from(x)+0.5-p[0])/r;if dx*dx>=1.0{continue}
                for y in lo[1]..=hi[1]{let dy=(f64::from(y)+0.5-p[1])/r;if dx*dx+dy*dy>=1.0{continue}
                    for z in lo[2]..=hi[2]{let dz=(f64::from(z)+0.5-p[2])/r;
                        if dx*dx+dy*dy+dz*dz>=1.0||!self.input.inside([x,y,z]){continue}
                        let idx=i64::from(x-base[0])+i64::from(y-base[1])*i64::from(w)+i64::from(z-base[2])*i64::from(w)*i64::from(h);
                        if !seen.insert(idx){continue}
                        if !self.input.writable([x,y,z])?{continue}
                        // Flags zero records the actual bulk-section write, not setBlock(flag2).
                        replaced|=self.replace_ore([x,y,z],targets,discard,0)?;
                    }
                }
            }
        }
        Ok(replaced)
    }
    fn end_island(&mut self,origin:Pos)->R<bool>{
        let mut radius=self.random.bounded(3)? as f32+4.0;let mut y=0;
        while radius>0.5{for x in (-radius).floor() as i32..=radius.ceil() as i32{
            for z in (-radius).floor() as i32..=radius.ceil() as i32{
                if ((x*x+z*z) as f32)<=(radius+1.0)*(radius+1.0){
                    // EndIslandFeature ignores setBlock return; clipped
                    // layers still consume the exact per-layer RNG draw.
                    let p=add(origin,[x,y,z])?;
                    if self.input.inside(p){self.write(p,self.default_state("minecraft:end_stone")?,3)?;}
                }
            }}
            radius-=self.random.bounded(2)? as f32+0.5;y-=1;
        }Ok(true)
    }
    fn spring(&mut self,v:&Value,p:Pos)->R<bool>{
        let valid=field(v,"valid_blocks")?;
        let above=add(p,[0,1,0])?;
        if !self.input.inside(above)||!self.holder_blocks(valid,self.state(above)?)?{return Ok(false)}
        let below=add(p,[0,-1,0])?;
        if flag(v,"requires_block_below",true)?&&(!self.input.inside(below)||!self.holder_blocks(valid,self.state(below)?)?){return Ok(false)}
        let old=self.state(p)?;
        if !self.air_state(old)?&&!self.holder_blocks(valid,old)?{return Ok(false)}
        let dirs=[[-1,0,0],[1,0,0],[0,0,-1],[0,0,1],[0,-1,0]];
        let mut rocks=0;let mut holes=0;
        for d in dirs{let q=add(p,d)?;if self.input.inside(q)&&self.holder_blocks(valid,self.state(q)?)?{rocks+=1}}
        for d in dirs{let q=add(p,d)?;if !self.input.inside(q)||self.air(q)?{holes+=1}}
        if rocks!=opt_int(v,"rock_count",4)?||holes!=opt_int(v,"hole_count",1)?{return Ok(false)}
        let state=field(v,"state")?;let fluid=text(field(state,"id")?)?;
        // Both official Source classes report isSource=true even when FALLING is true.
        if !matches!(fluid,"minecraft:water"|"minecraft:lava"){return Err(ExtFeatureError::UnverifiedFeature(format!("spring fluid {fluid}")))}
        let s=self.property(self.default_state(fluid)?,"level","0")?;
        self.write(p,s,2)?;self.ticks.push(TickIntent{pos:p,id:fluid.into(),fluid:true,delay:0});Ok(true)
    }
    fn disk(&mut self,v:&Value,origin:Pos)->R<bool>{
        let hh=int(field(v,"half_height")?)?;
        let radius=self.int_provider(field(v,"radius")?,0)?;
        if !(0..=64).contains(&radius)||!(0..=64).contains(&hh){return Err(ExtFeatureError::Capacity)}
        let target=field(v,"target")?;let provider=field(v,"state_provider")?;let mut placed=false;
        // BlockPos.betweenClosed: X varies fastest, Z outermost for one Y.
        for z in -radius..=radius{for x in -radius..=radius{
            if x*x+z*z>radius*radius{continue}
            let mut previous=false;
            for y in (-hh..=hh).rev(){
                let p=add(origin,[x,y,z])?;
                if self.predicate(target,p,0)?{
                    if let Some(s)=self.provider(provider,p,0)?{
                        self.write(p,s,2)?;
                        if !previous{for above in 1..=2{
                            let pos=add(p,[0,above,0])?;if self.air(pos)?{break}self.post.insert(pos);
                        }}
                        placed=true;previous=true;
                    }
                }else{previous=false}
            }
        }}Ok(placed)
    }
}

impl Builder<'_>{
    fn block_column(&mut self,v:&Value,origin:Pos)->R<bool>{
        let d=match text(field(v,"direction")?)?{"down"=>DIRECTIONS[0],"up"=>DIRECTIONS[1],"north"=>DIRECTIONS[2],"south"=>DIRECTIONS[3],"west"=>DIRECTIONS[4],"east"=>DIRECTIONS[5],_=>return Err(invalid("column direction"))};
        let layers=array(field(v,"layers")?)?;let mut heights=Vec::with_capacity(layers.len());let mut total=0i32;
        for layer in layers{let n=self.int_provider(field(layer,"height")?,0)?;if n<0{return Err(invalid("negative layer height"))}total=total.checked_add(n).ok_or(ExtFeatureError::Capacity)?;heights.push(n)}
        if total==0{return Ok(false)}if total>MAX_WRITES as i32{return Err(ExtFeatureError::Capacity)}
        let mut cursor=add(origin,d)?;let pred=field(v,"allowed_placement")?;
        for i in 0..total{
            if !self.predicate(pred,cursor,0)?{
                let mut remove=total-i;
                if flag(v,"prioritize_tip",false)?{
                    for n in &mut heights{let amount=remove.min(*n);*n-=amount;remove-=amount;if remove==0{break}}
                }else{
                    for n in heights.iter_mut().rev(){let amount=remove.min(*n);*n-=amount;remove-=amount;if remove==0{break}}
                }
                break
            }
            cursor=add(cursor,d)?;
        }
        cursor=origin;
        for (layer,n) in layers.iter().zip(heights){
            for _ in 0..n{
                let p=field(layer,"provider")?;
                let state=match self.provider(p,cursor,0)?{Some(s)=>s,None=>self.state(cursor)?};
                self.write(cursor,state,2)?;cursor=add(cursor,d)?;
            }
        }
        Ok(true)
    }
    fn simple_block(&mut self,v:&Value,p:Pos)->R<bool>{
        let Some(s)=self.provider(field(v,"to_place")?,p,0)? else{return Ok(false)};
        self.place_aquatic_block(v,p,s)
    }
    fn place_aquatic_block(&mut self,v:&Value,p:Pos,s:u32)->R<bool>{
        let name=self.name(s)?.to_owned();
        if !matches!(name.as_str(),"minecraft:sea_pickle"|"minecraft:seagrass"|"minecraft:tall_seagrass"){
            return Err(ExtFeatureError::UnverifiedFeature(format!("SimpleBlock survival/placement {name}")))
        }
        if !self.aquatic_survives(p,s)?{return Ok(false)}
        if name=="minecraft:tall_seagrass"{
            let above=add(p,[0,1,0])?;
            let old=self.state(above)?;
            if !self.air_state(old)?{
                if self.fluid(old)?!=self.fluid(s)?||!self.replaceable(old)?{return Ok(false)}
            }
            let lower=self.property(s,"half","lower")?;let upper=self.property(s,"half","upper")?;
            self.write(p,lower,2)?;self.write(above,upper,2)?;
        }else{self.write(p,s,2)?;}
        if flag(v,"schedule_tick",false)?{self.ticks.push(TickIntent{pos:p,id:name,fluid:false,delay:1})}
        Ok(true)
    }
    fn gateway_feature(&mut self,v:&Value,origin:Pos)->R<bool>{
        let air=self.default_state("minecraft:air")?;let bedrock=self.default_state("minecraft:bedrock")?;
        let gateway=self.default_state("minecraft:end_gateway")?;
        for z in -1..=1{for y in -2i32..=2{for x in -1..=1{
            let p=add(origin,[x,y,z])?;
            let s=if x==0&&y==0&&z==0{gateway}
                else if y==0{air}
                else if y.abs()==2{if x==0&&z==0{bedrock}else{air}}
                else if x==0||z==0{bedrock}else{air};
            if self.input.inside(p){self.write(p,s,3)?;}
        }}}
        if let Some(exit)=v.get("exit"){self.gateway.push(GatewayIntent{pos:origin,exit:pos(exit)?,exact:flag(v,"exact",false)?});}
        Ok(true)
    }
    fn selector(&mut self,t:&str,v:&Value,origin:Pos,config_id:&str,depth:usize)->R<AttemptOutcome>{
        if depth>MAX_RECURSION{return Err(ExtFeatureError::Capacity)}
        let (child,placed)=match t{
            "minecraft:simple_random_selector"=>{
                let a=array(field(v,"features")?)?;
                let i=self.random.bounded(u32::try_from(a.len()).map_err(|_|ExtFeatureError::Capacity)?)? as usize;
                (ChildLocator::Index(i),&a[i])
            },
            "minecraft:random_boolean_selector"=>{
                if self.random.boolean(){(ChildLocator::True,field(v,"feature_true")?)}else{(ChildLocator::False,field(v,"feature_false")?)}
            },
            "minecraft:random_selector"=>{
                let mut result=(ChildLocator::Default,field(v,"default")?);
                for (i,row) in array(field(v,"features")?)?.iter().enumerate(){
                    if self.random.float()<probability(field(row,"chance")?)?{result=(ChildLocator::Index(i),field(row,"feature")?);break}
                }
                result
            },
            "minecraft:weighted_random_selector"=>{
                let a=array(field(v,"features")?)?;
                let Some(i)=self.weighted_index(a)? else{return Ok(AttemptOutcome::Completed(false))};
                (ChildLocator::Index(i),field(&a[i],"data")?)
            },
            _=>return Err(ExtFeatureError::UnverifiedFeature(t.into()))
        };
        let reference=placed.as_str().map(str::to_owned);
        let owned=if let Some(id)=&reference{self.registry("placed_feature",id)?.clone()}else{placed.clone()};
        let continuation=AttemptOutcome::Deferred(FeatureContinuation{configured_id:config_id.into(),child,placed_reference:reference,origin});
        // Do not consume a selected child's RNG when the native placement pipeline
        // is unsupported. Only predicate-only placement can be evaluated locally.
        let placement=array(field(&owned,"placement")?)?;
        for modifier in placement{
            if text(field(modifier,"type")?)?!="minecraft:block_predicate_filter"{return Ok(continuation)}
        }
        let feature=field(&owned,"feature")?;
        let (id,config)=if let Some(name)=feature.as_str(){(name.to_owned(),self.registry("feature",name)?.clone())}else{(config_id.to_owned(),feature.clone())};
        let t=text(field(&config,"type")?)?;
        if !matches!(t,"minecraft:simple_block"|"minecraft:block_column"){return Ok(continuation)}
        for modifier in placement{if !self.predicate(field(modifier,"predicate")?,origin,0)?{return Ok(AttemptOutcome::Completed(false))}}
        self.feature(&config,origin,&id,depth+1)
    }
    fn feature(&mut self,config:&Value,origin:Pos,id:&str,depth:usize)->R<AttemptOutcome>{
        if depth>MAX_RECURSION{return Err(ExtFeatureError::Capacity)}
        if !self.input.inside(origin){return Err(missing(format!("outside feature origin {origin:?}")))}
        let t=text(field(config,"type")?)?;let v=config;
        let result=match t{
            "minecraft:ore"=>self.ore(v,origin,false)?,
            "minecraft:scattered_ore"=>self.ore(v,origin,true)?,
            "minecraft:disk"=>self.disk(v,origin)?,
            "minecraft:spring_feature"=>self.spring(v,origin)?,
            "minecraft:end_island"=>self.end_island(origin)?,
            "minecraft:block_column"=>self.block_column(v,origin)?,
            "minecraft:simple_block"=>self.simple_block(v,origin)?,
            "minecraft:end_gateway"=>self.gateway_feature(v,origin)?,
            "minecraft:monster_room"=>self.monster_room(origin)?,
            "minecraft:huge_red_mushroom"=>self.mushroom(v,origin,true)?,
            "minecraft:huge_brown_mushroom"=>self.mushroom(v,origin,false)?,
            "minecraft:bamboo"=>self.bamboo(v,origin)?,
            "minecraft:delta_feature"=>self.delta(v,origin)?,
            "minecraft:simple_random_selector"|"minecraft:random_boolean_selector"|"minecraft:random_selector"|"minecraft:weighted_random_selector"=>return self.selector(t,v,origin,id,depth+1),
            _=>return Err(ExtFeatureError::UnverifiedFeature(t.into()))
        };
        Ok(AttemptOutcome::Completed(result))
    }
}
/// Plans one exact configured-feature attempt; callers select the official
/// configured ID and supply the native RNG state after placement selection.
pub fn plan_feature_attempt<'a>(assets:&'a WorldgenAssets,region:&'a ExtRegion<'a>,configured_id:&str,origin:Pos,random:ExtFeatureRandom)->R<ExtFeatureAttempt>{
    let mut b=Builder::new(assets,region,random)?;
    let config=b.registry("feature",configured_id)?.clone();
    let result=b.feature(&config,origin,configured_id,0)?;
    Ok(b.finish(region.stamp,result))
}

#[derive(Clone,Debug)]
pub struct BaseNoiseColumn{pub min_y:i32,pub states:Vec<u32> }
impl BaseNoiseColumn{
    fn get(&self,y:i32)->R<u32>{
        let offset=y.checked_sub(self.min_y).ok_or(ExtFeatureError::Overflow)?;
        usize::try_from(offset).ok().and_then(|i|self.states.get(i)).copied().ok_or_else(||missing(format!("base noise column y={y}")))
    }
}
/// Inputs from ChunkGenerator.getBaseColumn, not decorated chunk snapshots.
/// Sturdiness is the exact EmptyBlockGetter/position/UP face predicate; the
/// biome IDs are native noise-biome lookups at quart coordinates.
pub struct NetherFossilContext{
    pub stamp:ExtStamp,
    pub base_columns:BTreeMap<(i32,i32),BaseNoiseColumn>,
    pub sturdy_up:BTreeMap<(Pos,u32),bool>,
    pub noise_biomes:BTreeMap<Pos,String>,
}
/// Plans one official Nether Fossil structure-start piece after the caller's
/// structure-set selection. The selected template is deferred to native
/// structure postprocessing (STRUCTURE_AND_AIR processor). No block receipt.
pub fn plan_nether_fossil<'a>(assets:&'a WorldgenAssets,region:&'a ExtRegion<'a>,ctx:&NetherFossilContext,chunk:(i32,i32),random:ExtFeatureRandom)->R<ExtFeatureAttempt>{
    let mut b=Builder::new(assets,region,random)?;
    if ctx.stamp!=region.stamp||ctx.base_columns.len()>256||ctx.sturdy_up.len()>MAX_WRITES||ctx.noise_biomes.len()>MAX_WRITES{return Err(ExtFeatureError::Stale)}
    let settings=assets.noise_settings.get("minecraft:nether").ok_or_else(||missing("Nether noise settings"))?;
    let structure=b.registry("structure","minecraft:nether_fossil")?;
    let height=field(structure,"height")?;
    if text(field(structure,"type")?)?!="minecraft:nether_fossil"||text(field(height,"type")?)?!="minecraft:uniform"{return Err(invalid("official Nether Fossil configuration"))}
    let lower=int(field(field(height,"min_inclusive")?,"absolute")?)?;
    let top=int(field(field(height,"max_inclusive")?,"below_top")?)?;
    let biome_tag=text(field(structure,"biomes")?)?.strip_prefix('#').ok_or_else(||invalid("Nether Fossil biome tag"))?.to_owned();
    let x=mul(chunk.0,16)?.checked_add(b.random.bounded(16)? as i32).ok_or(ExtFeatureError::Overflow)?;
    let z=mul(chunk.1,16)?.checked_add(b.random.bounded(16)? as i32).ok_or(ExtFeatureError::Overflow)?;
    let min_y=region.min_y.max(settings.min_y);let depth=(region.max_y_exclusive-region.min_y).min(settings.height);
    let upper=min_y.checked_add(depth).and_then(|n|n.checked_sub(1)).and_then(|n|n.checked_sub(top)).ok_or(ExtFeatureError::Overflow)?;
    let mut y=if upper<lower{lower}else{b.random.inclusive(lower,upper)?};
    let col=ctx.base_columns.get(&(x,z)).ok_or_else(||missing(format!("native base noise column ({x},{z})")))?;
    if col.states.len()>512{return Err(ExtFeatureError::Capacity)}
    let sea=settings.sea_level;
    while y>sea{
        let upper=col.get(y)?;y-=1;let lower=col.get(y)?;
        if !b.air_state(upper)?{continue}
        if b.name(lower)?=="minecraft:soul_sand"{break}
        let p=[x,y,z];
        if *ctx.sturdy_up.get(&(p,lower)).ok_or_else(||missing(format!("EmptyBlockGetter sturdy UP {p:?}/{lower}")))?{break}
    }
    if y<=sea{return Ok(b.finish(region.stamp,AttemptOutcome::Completed(false)))}
    let p=[x,y,z];
    let quart=p.map(|n|n.div_euclid(4));
    let biome=ctx.noise_biomes.get(&quart).ok_or_else(||missing(format!("native structure noise biome {quart:?}")))?;
    let allowed=assets.biome_tags.get(&biome_tag).ok_or_else(||invalid("Nether Fossil biome tag contents"))?;
    if !allowed.contains(biome){return Ok(b.finish(region.stamp,AttemptOutcome::Completed(false)))}
    // GenerationStub invokes its piece supplier only after the biome predicate.
    let rotation=[BlockRotation::None,BlockRotation::Clockwise90,BlockRotation::Clockwise180,BlockRotation::Counterclockwise90][b.random.bounded(4)? as usize];
    let index=b.random.bounded(14)?+1;
    let template_id=format!("minecraft:nether_fossils/fossil_{index}");
    let template=assets.templates.get(&template_id).map_err(|err|invalid(err.to_string()))?;
    let transform=TemplateTransform{origin:p,pivot:[0;3],rotation,mirror:BlockMirror::None};
    let bounds=transform.bounds(template.size).map_err(|e|invalid(e.to_string()))?;
    b.templates.push(TemplateIntent{template_id,transform,bounds,ignore_structure_and_air:true});
    Ok(b.finish(region.stamp,AttemptOutcome::Completed(true)))
}

impl Builder<'_>{
    fn chest_facing(&self,p:Pos,base:u32)->R<u32>{
        let mut single=None;
        for (i,d) in HORIZONTAL.iter().copied().enumerate(){
            let at=add(p,d)?;let s=self.state(at)?;
            if self.name(s)?=="minecraft:chest"{return Ok(base)}
            if self.solid_render(at)?{if single.is_some(){single=None;break}else{single=Some(i)}}
        }
        let names=["north","east","south","west"];
        if let Some(i)=single{return self.property(base,"facing",names[(i+2)%4])}
        let desc=self.assets.transforms.describe(base).ok_or_else(||invalid("chest state"))?;
        let value=desc.properties.get("facing").ok_or_else(||invalid("chest facing"))?;
        let mut i=names.iter().position(|x|*x==value).ok_or_else(||invalid("horizontal chest facing"))?;
        if self.solid_render(add(p,HORIZONTAL[i])?)?{i=(i+2)%4}
        if self.solid_render(add(p,HORIZONTAL[i])?)?{i=(i+1)%4}
        if self.solid_render(add(p,HORIZONTAL[i])?)?{i=(i+2)%4}
        self.property(base,"facing",names[i])
    }
    fn monster_room(&mut self,p:Pos)->R<bool>{
        let hx=self.random.bounded(2)? as i32+2;let hz=self.random.bounded(2)? as i32+2;
        let ex=hx+1;let ez=hz+1;let mut openings=0;
        for x in -ex..=ex{for y in -1..=4{for z in -ez..=ez{
            let at=add(p,[x,y,z])?;let solid=self.solid(at)?;
            if (y==-1||y==4)&&!solid{return Ok(false)}
            if y==0&&(x.abs()==ex||z.abs()==ez)&&self.air(at)?&&self.air(add(at,[0,1,0])?)?{openings+=1}
        }}}
        if !(1..=5).contains(&openings){return Ok(false)}
        let air=self.default_state("minecraft:cave_air")?;let cobble=self.default_state("minecraft:cobblestone")?;
        let mossy=self.default_state("minecraft:mossy_cobblestone")?;let chest=self.default_state("minecraft:chest")?;
        let spawner=self.default_state("minecraft:spawner")?;
        // Existing spawner NBT can carry weighted spawn potentials affecting
        // setEntityId's subsequent RNG. Never assume a fresh default instance.
        if self.name(self.state(p)?)?=="minecraft:spawner"{return Err(missing("existing center spawner NBT/RNG semantics"))}
        for x in -ex..=ex{for y in (-1..=3).rev(){for z in -ez..=ez{
            let at=add(p,[x,y,z])?;let s=self.state(at)?;
            let boundary=x.abs()==ex||z.abs()==ez||y==-1;
            if boundary{
                if at[1]>=self.input.min_y()&&!self.solid(add(at,[0,-1,0])?)?{self.write(at,air,2)?;}
                else if self.facts(s)?.solid&&self.name(s)?!="minecraft:chest"{
                    let state=if y==-1&&self.random.bounded(4)?!=0{mossy}else{cobble};self.safe_write(at,state)?;
                }
            }else if !matches!(self.name(s)?,"minecraft:chest"|"minecraft:spawner"){self.safe_write(at,air)?;}
        }}}
        for _ in 0..2{
            for _ in 0..3{
                let x=self.random.inclusive(-hx,hx)?;let z=self.random.inclusive(-hz,hz)?;
                let at=add(p,[x,0,z])?;
                if !self.air(at)?{continue}
                let mut count=0;
                for d in HORIZONTAL{if self.solid(add(at,d)?)?{count+=1}}
                if count!=1{continue}
                let state=self.chest_facing(at,chest)?;
                if self.safe_write(at,state)?{
                    // This is a proposed new ChestBlockEntity, not a real loot
                    // receipt. Apply only if the native owner creates that BE.
                    self.chest.push(ChestLootIntent{pos:at,loot_table:"minecraft:chests/simple_dungeon".into(),loot_seed:self.random.long()});
                }
                break
            }
        }
        if self.safe_write(p,spawner)?{
            // Fresh BaseSpawner has empty weighted spawn potentials. The owner
            // must reject a divergent BE postimage rather than use these draws.
            let entity=["minecraft:skeleton","minecraft:zombie","minecraft:zombie","minecraft:spider"][self.random.bounded(4)? as usize];
            self.chest.retain(|v|v.pos!=p);
            self.spawner.push(SpawnerIntent{pos:p,entity_id:entity.into()});
        }
        Ok(true)
    }
}

pub(crate) struct StagedFeaturePlan{
    pub(crate) completed:bool,
    pub(crate) writes:Vec<ExtBlockWrite>,
    pub(crate) postprocess:BTreeSet<Pos>,
}
/// A complete decoded local region carries its caller-supplied build
/// bounds. The legacy standard-chunk test caller remains supported without
/// inferring a dimension from block states.
pub(crate) enum LocalDecorationSource<'a>{
    Region(&'a DecorationRegion),
    Standard(&'a BTreeMap<(i32,i32),DecodedChunk>),
}
impl<'a> From<&'a DecorationRegion> for LocalDecorationSource<'a>{
    fn from(region:&'a DecorationRegion)->Self{Self::Region(region)}
}
impl<'a> From<&'a BTreeMap<(i32,i32),DecodedChunk>> for LocalDecorationSource<'a>{
    fn from(chunks:&'a BTreeMap<(i32,i32),DecodedChunk>)->Self{Self::Standard(chunks)}
}
impl<'a> LocalDecorationSource<'a>{
    fn input(self,staged:&'a BTreeMap<DecorationPos,u32>)->FeatureInput<'a>{
        let (chunks,bounds)=match self{
            Self::Region(region)=>(region.chunks(),region.build_bounds()),
            Self::Standard(chunks)=>(chunks,MIN_Y..MAX_Y_EXCLUSIVE),
        };
        FeatureInput::Decoration{chunks,staged,min_y:bounds.start,max_y:bounds.end}
    }
}
/// The caller's exclusive FeatureTxn owns the postimage. No synthetic epoch,
/// guessed facts, cloned world, or reset RNG seed enters this path.
pub(crate) fn stage_feature<'a>(assets:&'a WorldgenAssets,source:impl Into<LocalDecorationSource<'a>>,
    staged:&'a BTreeMap<DecorationPos,u32>,random:&mut WorldgenRandom,config:&Value,origin:Pos)->R<StagedFeaturePlan>{
    let input=source.into().input(staged);
    let mut b=Builder::with_input(assets,input,ExtFeatureRandom::xoroshiro(random.clone()));
    let t=text(field(config,"type")?)?;
    let result=b.feature(config,origin,"",0);
    finish_staged_plan(b,random,result,t)
}
pub(crate) fn stage_aquatic<'a>(assets:&'a WorldgenAssets,source:impl Into<LocalDecorationSource<'a>>,
    staged:&'a BTreeMap<DecorationPos,u32>,random:&mut WorldgenRandom,config:&Value,origin:Pos,state:u32)->R<StagedFeaturePlan>{
    let input=source.into().input(staged);
    let mut b=Builder::with_input(assets,input,ExtFeatureRandom::xoroshiro(random.clone()));
    let result=b.place_aquatic_block(config,origin,state).map(AttemptOutcome::Completed);
    finish_staged_plan(b,random,result,"minecraft:simple_block")
}
fn finish_staged_plan(b:Builder<'_>,random:&mut WorldgenRandom,result:R<AttemptOutcome>,feature_type:&str)->R<StagedFeaturePlan>{
    let Builder{random:after,writes,post,chest,spawner,templates,gateway,ticks,..}=b;
    match after{
        ExtFeatureRandom::WorldgenXoroshiro(source)=>*random=source,
        ExtFeatureRandom::Legacy{..}=>return Err(invalid("local decoration random variant changed"))
    }
    let outcome=result?;
    let AttemptOutcome::Completed(completed)=outcome else{return Err(missing("nested placement continuation requires the owning placement chain"))};
    // Existing FeatureTxn can stage block/postprocess results only. Reject a
    // complete plan that would need an unbound native block-entity or tick
    // disposition. End gateway creates a BE even with no explicit exit.
    if completed&&(matches!(feature_type,"minecraft:end_gateway"|"minecraft:monster_room")||
        !chest.is_empty()||!spawner.is_empty()||!templates.is_empty()||!gateway.is_empty()||!ticks.is_empty()){
        return Err(missing(format!("native BE/tick/template ownership for {feature_type}")))
    }
    Ok(StagedFeaturePlan{completed,writes:writes.into_values().collect(),postprocess:post})
}

impl Builder<'_>{
    fn mushroom_set(&mut self,p:Pos,state:u32)->R<()>{
        let prior=self.state(p)?;
        if self.air_state(prior)?||self.tag("minecraft:replaceable_by_mushrooms",prior)?{self.write(p,state,3)?}
        Ok(())
    }
    fn mushroom(&mut self,v:&Value,p:Pos,red:bool)->R<bool>{
        let mut height=self.random.bounded(3)? as i32+4;
        if self.random.bounded(12)?==0{height*=2}
        let radius=opt_int(v,"foliage_radius",2)?;
        if !(1..=16).contains(&radius){return Err(ExtFeatureError::Capacity)}
        if p[1]<=self.input.min_y()||add(p,[0,height+1,0])?[1]>=self.input.max_y(){return Ok(false)}
        if !self.predicate(field(v,"can_place_on")?,add(p,[0,-1,0])?,0)?{return Ok(false)}
        // AbstractHugeMushroomFeature.isValidPosition passes (-1,-1,radius,y)
        // to both subtypes. Red's getTreeRadiusForHeight then always returns
        // zero; Brown returns radius precisely above layer 3.
        for y in 0..=height{
            let reach=if !red&&y>3{radius}else{0};
            for x in -reach..=reach{for z in -reach..=reach{
                let prior=self.state(add(p,[x,y,z])?)?;
                if !self.air_state(prior)?&&!self.tag("minecraft:leaves",prior)?{return Ok(false)}
            }}
        }
        let cap=field(v,"cap_provider")?;let stem=field(v,"stem_provider")?;
        if red{
            for y in height-3..=height{
                let reach=if y==height{radius-1}else{radius};let inner=radius-2;
                for x in -reach..=reach{for z in -reach..=reach{
                    let edge_x=x.abs()==reach;let edge_z=z.abs()==reach;
                    if y<height&&edge_x==edge_z{continue}
                    let mut state=match self.provider(cap,p,0)?{Some(id)=>id,None=>self.state(p)?};
                    let data=self.assets.transforms.describe(state).ok_or_else(||invalid("mushroom cap state"))?;
                    if ["up","west","east","north","south"].iter().all(|name|data.properties.contains_key(*name)){
                        for (key,value) in [("up",y>=height-1),("west",x< -inner),("east",x>inner),("north",z< -inner),("south",z>inner)]{
                            state=self.property(state,key,if value{"true"}else{"false"})?;
                        }
                    }
                    self.mushroom_set(add(p,[x,y,z])?,state)?;
                }}
            }
        }else{
            for x in -radius..=radius{for z in -radius..=radius{
                let ex=x.abs()==radius;let ez=z.abs()==radius;
                if ex&&ez{continue}
                let mut state=match self.provider(cap,p,0)?{Some(id)=>id,None=>self.state(p)?};
                let data=self.assets.transforms.describe(state).ok_or_else(||invalid("mushroom cap state"))?;
                if ["west","east","north","south"].iter().all(|name|data.properties.contains_key(*name)){
                    for (key,value) in [
                        ("west",x== -radius||(ez&&x==1-radius)),
                        ("east",x==radius||(ez&&x==radius-1)),
                        ("north",z== -radius||(ex&&z==1-radius)),
                        ("south",z==radius||(ex&&z==radius-1))]{
                        state=self.property(state,key,if value{"true"}else{"false"})?;
                    }
                }
                self.mushroom_set(add(p,[x,height,z])?,state)?;
            }}
        }
        // Both Java cap and stem providers sample at the ORIGIN, not the
        // individual target, and sample even if target replacement is denied.
        for y in 0..height{
            let state=match self.provider(stem,p,0)?{Some(id)=>id,None=>self.state(p)?};
            self.mushroom_set(add(p,[0,y,0])?,state)?;
        }
        Ok(true)
    }
    fn world_surface(&self,x:i32,z:i32)->R<i32>{
        for y in (self.input.min_y()..self.input.max_y()).rev(){if !self.air([x,y,z])?{return Ok(y+1)}}
        Ok(self.input.min_y())
    }
    fn bamboo(&mut self,v:&Value,p:Pos)->R<bool>{
        if !self.air(p)?{return Ok(false)}
        let below=self.state(add(p,[0,-1,0])?)?;
        // Native BambooFeature returns true for empty origin even when
        // BambooStalkBlock.canSurvive is false.
        if !self.tag("minecraft:supports_bamboo",below)?{return Ok(true)}
        let height=self.random.bounded(12)? as i32+5;
        if self.random.float()<probability(field(v,"probability")?)?{
            let radius=self.random.bounded(4)? as i32+1;
            let podzol=self.default_state("minecraft:podzol")?;
            for dx in -radius..=radius{for dz in -radius..=radius{
                if dx*dx+dz*dz>radius*radius{continue}
                let q=add(p,[dx,0,dz])?;let top=self.world_surface(q[0],q[2])?-1;
                let at=[q[0],top,q[2]];
                if self.tag("minecraft:beneath_bamboo_podzol_replaceable",self.state(at)?)?{self.write(at,podzol,2)?}
            }}
        }
        let base=self.default_state("minecraft:bamboo")?;
        let trunk=self.property(self.property(self.property(base,"age","1")?,"leaves","none")?,"stage","0")?;
        let large=self.property(trunk,"leaves","large")?;
        let small=self.property(trunk,"leaves","small")?;
        let final_large=self.property(large,"stage","1")?;
        let mut cursor=p;
        for _ in 0..height{
            if !self.air(cursor)?{break}
            self.write(cursor,trunk,2)?;cursor=add(cursor,[0,1,0])?;
        }
        if cursor[1]-p[1]>=3{
            // Bytecode writes at the cursor immediately after the trunk loop,
            // then one/two below (including an obstructing top cell).
            self.write(cursor,final_large,2)?;
            self.write(add(cursor,[0,-1,0])?,large,2)?;
            self.write(add(cursor,[0,-2,0])?,small,2)?;
        }
        Ok(true)
    }
    fn clear_delta(&self,p:Pos,contents:u32)->R<bool>{
        let old=self.state(p)?;
        if self.name(old)?==self.name(contents)?||matches!(self.name(old)?,
            "minecraft:bedrock"|"minecraft:nether_bricks"|"minecraft:nether_brick_fence"|
            "minecraft:nether_brick_stairs"|"minecraft:nether_wart"|"minecraft:chest"|"minecraft:spawner"){return Ok(false)}
        for (i,d) in DIRECTIONS.into_iter().enumerate(){if self.air(add(p,d)?)?!=(i==1){return Ok(false)}}
        Ok(true)
    }
    fn delta(&mut self,v:&Value,p:Pos)->R<bool>{
        let with_rim=self.random.double()<0.9;
        let rx=if with_rim{self.int_provider(field(v,"rim_size")?,0)?}else{0};
        let rz=if with_rim{self.int_provider(field(v,"rim_size")?,0)?}else{0};
        let emit_rim=with_rim&&rx!=0&&rz!=0;
        let sx=self.int_provider(field(v,"size")?,0)?;let sz=self.int_provider(field(v,"size")?,0)?;
        if [rx,rz,sx,sz].into_iter().any(|n|!(0..=16).contains(&n)){return Err(ExtFeatureError::Capacity)}
        let contents=self.config_state(field(v,"contents")?)?;let rim=self.config_state(field(v,"rim")?)?;
        let mut placed=false;
        // BlockPos$3 manhattanOrdered: depth ascending, x ascending,
        // positive z then negative mirror (0 only once), Y=0. Delta stops
        // at max(sx,sz), not sx+sz or a Euclidean radius.
        for depth in 0..=sx.max(sz){
            let max_x=depth.min(sx);
            for x in -max_x..=max_x{
                let z=depth-x.abs();if z>sz{continue}
                let zs=[z,-z];
                for &z in &zs[..if z==0{1}else{2}]{
                    let at=add(p,[x,0,z])?;
                    if !self.clear_delta(at,contents)?{continue}
                    if emit_rim{self.write(at,rim,3)?;placed=true;}
                    let q=add(at,[rx,0,rz])?;
                    if self.clear_delta(q,contents)?{self.write(q,contents,3)?;placed=true;}
                }
            }
        }
        Ok(placed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worldgen_features::tests::official_fixture;

    fn block_id(name: &str) -> u32 {
        resolve_block_state_id(name, &[]).expect("valid official MC 26.3 block id")
    }

    fn make_base_column(height: usize, floor_y: usize, floor_state: u32, under_state: u32, air_state: u32) -> BaseNoiseColumn {
        let mut states = vec![air_state; height];
        for state in states.iter_mut().take(floor_y) {
            *state = under_state;
        }
        states[floor_y] = floor_state;
        BaseNoiseColumn { min_y: 0, states }
    }

    #[test]
    fn wg3b3_plan_nether_fossil_real_templates_soul_sand_sturdiness_and_biome() {
        let (assets, _) = official_fixture();

        // 1. All 14 official MC 26.3 nether_fossils/fossil_1..=14 templates must be loaded with positive bounds.
        for idx in 1..=14 {
            let id = format!("minecraft:nether_fossils/fossil_{idx}");
            let template = assets
                .templates
                .get(&id)
                .expect("official nether fossil template must exist in server.jar");
            assert!(
                template.size[0] > 0 && template.size[1] > 0 && template.size[2] > 0,
                "template {id} must have non-zero 3D size, got {:?}",
                template.size
            );
        }

        let air = block_id("minecraft:air");
        let netherrack = block_id("minecraft:netherrack");
        let soul_sand = block_id("minecraft:soul_sand");
        let basalt = block_id("minecraft:basalt");

        let chunk_00 = DecodedChunk::empty(0, 0);
        let stamp = ExtStamp {
            world_epoch: 1,
            region_revision: 1,
            attempt_id: 1,
        };
        let region = ExtRegion {
            stamp,
            min_y: 0,
            max_y_exclusive: 128,
            chunks: BTreeMap::from([((0, 0), &chunk_00)]),
            writable_chunks: BTreeSet::from([(0, 0)]),
            ocean_floor_wg: BTreeMap::new(),
            state_facts: BTreeMap::new(),
            survival: BTreeMap::new(),
        };

        // 2. Soul sand landing path: sturdy_up ONLY records air=false (NO soul_sand entry!),
        //    proving soul_sand short-circuits without consulting sturdy_up.
        let mut soul_columns = BTreeMap::new();
        let mut air_not_sturdy = BTreeMap::new();
        for x in 0..16 {
            for z in 0..16 {
                soul_columns.insert((x, z), make_base_column(128, 41, soul_sand, netherrack, air));
                for y in 0..128 {
                    air_not_sturdy.insert(([x, y, z], air), false);
                }
            }
        }
        let mut soul_biomes = BTreeMap::new();
        for qx in 0..4 {
            for qy in 0..32 {
                for qz in 0..4 {
                    soul_biomes.insert([qx, qy, qz], "minecraft:soul_sand_valley".to_owned());
                }
            }
        }
        let soul_ctx = NetherFossilContext {
            stamp,
            base_columns: soul_columns,
            sturdy_up: air_not_sturdy.clone(),
            noise_biomes: soul_biomes.clone(),
        };

        let mut seen_templates = BTreeSet::new();
        let mut seen_rotations = BTreeSet::new();
        let mut landed_seed = None;
        let mut landed_count = 0usize;
        for seed in 1..=80i64 {
            let attempt = plan_nether_fossil(
                assets,
                &region,
                &soul_ctx,
                (0, 0),
                ExtFeatureRandom::legacy(seed * 613),
            )
            .expect("plan_nether_fossil on soul_sand_valley soul_sand floor must succeed");
            let plan = attempt.clip(0, 0).expect("clip(0, 0) must succeed");
            if attempt.outcome == AttemptOutcome::Completed(true) {
                landed_count += 1;
                landed_seed.get_or_insert(seed * 613);
                assert_eq!(plan.templates.len(), 1);
                let intent = &plan.templates[0];
                assert!(intent.ignore_structure_and_air);
                assert_eq!(intent.transform.origin[1], 41);
                assert!((0..16).contains(&intent.transform.origin[0]));
                assert!((0..16).contains(&intent.transform.origin[2]));
                let tmpl = assets
                    .templates
                    .get(&intent.template_id)
                    .expect("selected template must exist");
                let expected_bounds = intent
                    .transform
                    .bounds(tmpl.size)
                    .expect("valid template bounds");
                assert_eq!(intent.bounds, expected_bounds);
                seen_templates.insert(intent.template_id.clone());
                seen_rotations.insert(format!("{:?}", intent.transform.rotation));
            } else {
                assert_eq!(attempt.outcome, AttemptOutcome::Completed(false));
                assert!(plan.templates.is_empty());
            }
        }
        let landed_seed = landed_seed.expect("at least one seed must start above y=41 and land on soul_sand");
        assert!(landed_count >= 40, "expected >=40 fossil landings above y=41, got {landed_count}");
        assert!(
            seen_templates.len() >= 6,
            "plan_nether_fossil must sample across fossil_1..=14, got {seen_templates:?}"
        );
        assert!(
            seen_rotations.len() >= 3,
            "plan_nether_fossil must sample multiple rotations, got {seen_rotations:?}"
        );

        // 3. UP sturdiness path (non-soul_sand basalt floor at y=45):
        //    3a. sturdy_up=true -> lands at y=45 with Completed(true)
        let mut basalt_columns = BTreeMap::new();
        let mut sturdy_true = air_not_sturdy.clone();
        let mut sturdy_false = air_not_sturdy.clone();
        for x in 0..16 {
            for z in 0..16 {
                basalt_columns.insert((x, z), make_base_column(128, 45, basalt, netherrack, air));
                sturdy_true.insert(([x, 45, z], basalt), true);
                sturdy_false.insert(([x, 45, z], basalt), false);
                for y in 0..128 {
                    sturdy_false.entry(([x, y, z], netherrack)).or_insert(false);
                }
            }
        }
        let basalt_ok_ctx = NetherFossilContext {
            stamp,
            base_columns: basalt_columns.clone(),
            sturdy_up: sturdy_true,
            noise_biomes: soul_biomes.clone(),
        };
        let mut basalt_landed_seed = None;
        for seed in 1..=32i64 {
            let attempt = plan_nether_fossil(
                assets,
                &region,
                &basalt_ok_ctx,
                (0, 0),
                ExtFeatureRandom::legacy(seed * 271),
            )
            .expect("basalt with sturdy_up=true must succeed");
            if attempt.outcome == AttemptOutcome::Completed(true) {
                let plan = attempt.clip(0, 0).expect("clip");
                assert_eq!(plan.templates.len(), 1);
                assert_eq!(plan.templates[0].transform.origin[1], 45);
                basalt_landed_seed = Some(seed * 271);
                break;
            }
        }
        let basalt_landed_seed = basalt_landed_seed.expect("sturdy_up=true on basalt at y=45 must land a fossil");

        //    3b. sturdy_up=false all the way to sea_level -> Completed(false), 0 templates
        let basalt_unsteady_ctx = NetherFossilContext {
            stamp,
            base_columns: basalt_columns.clone(),
            sturdy_up: sturdy_false,
            noise_biomes: soul_biomes.clone(),
        };
        let unsteady = plan_nether_fossil(
            assets,
            &region,
            &basalt_unsteady_ctx,
            (0, 0),
            ExtFeatureRandom::legacy(basalt_landed_seed),
        )
        .expect("unsteady basalt scans to sea level and returns Completed(false)");
        assert_eq!(unsteady.outcome, AttemptOutcome::Completed(false));
        assert!(unsteady.clip(0, 0).expect("clip").templates.is_empty());

        //    3c. Missing sturdy_up entry for non-soul_sand basalt (air entries present) -> fail closed MissingContext
        let basalt_missing_ctx = NetherFossilContext {
            stamp,
            base_columns: basalt_columns,
            sturdy_up: air_not_sturdy.clone(),
            noise_biomes: soul_biomes,
        };
        let missing_sturdy_err = plan_nether_fossil(
            assets,
            &region,
            &basalt_missing_ctx,
            (0, 0),
            ExtFeatureRandom::legacy(basalt_landed_seed),
        )
        .expect_err("missing sturdy_up for non-soul_sand basalt must fail closed");
        assert!(matches!(
            missing_sturdy_err,
            ExtFeatureError::MissingContext(msg) if msg.contains("sturdy UP")
        ));

        // 4. Quart biome check (using landed_seed guaranteed to reach biome predicate):
        //    disallowed biome -> Completed(false); missing quart -> MissingContext.
        let mut wrong_biomes = BTreeMap::new();
        for qx in 0..4 {
            for qy in 0..32 {
                for qz in 0..4 {
                    wrong_biomes.insert([qx, qy, qz], "minecraft:nether_wastes".to_owned());
                }
            }
        }
        let wrong_biome_ctx = NetherFossilContext {
            stamp,
            base_columns: soul_ctx.base_columns.clone(),
            sturdy_up: air_not_sturdy.clone(),
            noise_biomes: wrong_biomes,
        };
        let wrong_biome = plan_nether_fossil(
            assets,
            &region,
            &wrong_biome_ctx,
            (0, 0),
            ExtFeatureRandom::legacy(landed_seed),
        )
        .expect("non-soul_sand_valley biome returns Completed(false)");
        assert_eq!(wrong_biome.outcome, AttemptOutcome::Completed(false));
        assert!(wrong_biome.clip(0, 0).expect("clip").templates.is_empty());

        let missing_biome_ctx = NetherFossilContext {
            stamp,
            base_columns: soul_ctx.base_columns.clone(),
            sturdy_up: air_not_sturdy,
            noise_biomes: BTreeMap::new(),
        };
        let missing_biome_err = plan_nether_fossil(
            assets,
            &region,
            &missing_biome_ctx,
            (0, 0),
            ExtFeatureRandom::legacy(landed_seed),
        )
        .expect_err("missing noise biome quart must fail closed");
        assert!(matches!(
            missing_biome_err,
            ExtFeatureError::MissingContext(msg) if msg.contains("noise biome")
        ));

        // 5. Stale stamp & missing base column fail closed.
        let stale_ctx = NetherFossilContext {
            stamp: ExtStamp {
                world_epoch: 1,
                region_revision: 2,
                attempt_id: 1,
            },
            base_columns: soul_ctx.base_columns.clone(),
            sturdy_up: BTreeMap::new(),
            noise_biomes: soul_ctx.noise_biomes.clone(),
        };
        assert_eq!(
            plan_nether_fossil(assets, &region, &stale_ctx, (0, 0), ExtFeatureRandom::legacy(1))
                .expect_err("mismatched stamp must fail with Stale"),
            ExtFeatureError::Stale
        );

        let empty_col_ctx = NetherFossilContext {
            stamp,
            base_columns: BTreeMap::new(),
            sturdy_up: BTreeMap::new(),
            noise_biomes: soul_ctx.noise_biomes.clone(),
        };
        assert!(matches!(
            plan_nether_fossil(assets, &region, &empty_col_ctx, (0, 0), ExtFeatureRandom::legacy(1)),
            Err(ExtFeatureError::MissingContext(_))
        ));
    }

    #[test]
    fn wg3b3_plan_feature_attempt_ore_gateway_monster_room_and_negative_guards() {
        let (assets, _) = official_fixture();

        let air = block_id("minecraft:air");
        let cave_air = block_id("minecraft:cave_air");
        let stone = block_id("minecraft:stone");
        let cobble = block_id("minecraft:cobblestone");
        let mossy = block_id("minecraft:mossy_cobblestone");
        let spawner = block_id("minecraft:spawner");
        let chest = block_id("minecraft:chest");
        let solid_fact = StateFacts {
            solid: true,
            solid_render: true,
            replaceable: false,
            fluid: None,
        };
        let air_fact = StateFacts {
            solid: false,
            solid_render: false,
            replaceable: true,
            fluid: None,
        };

        let stamp = ExtStamp {
            world_epoch: 7,
            region_revision: 3,
            attempt_id: 11,
        };

        // 1. Witnessed plan_feature_attempt on minecraft:ore_iron -> bulk-section flag 0 writes & chunk clip
        let mut stone_chunks = BTreeMap::new();
        let mut writable = BTreeSet::new();
        for cx in -1..=1 {
            for cz in -1..=1 {
                let mut chunk = DecodedChunk::empty(cx, cz);
                for y in 0..=60 {
                    for lz in 0..16 {
                        for lx in 0..16 {
                            chunk.set_block(lx, y, lz, stone);
                        }
                    }
                }
                stone_chunks.insert((cx, cz), chunk);
                writable.insert((cx, cz));
            }
        }
        let mut ocean_floor_wg = BTreeMap::new();
        for x in -16..=31 {
            for z in -16..=31 {
                ocean_floor_wg.insert((x, z), 61);
            }
        }
        let stone_refs: BTreeMap<(i32, i32), &DecodedChunk> =
            stone_chunks.iter().map(|(&k, v)| (k, v)).collect();
        let ore_region = ExtRegion {
            stamp,
            min_y: MIN_Y,
            max_y_exclusive: MAX_Y_EXCLUSIVE,
            chunks: stone_refs,
            writable_chunks: writable.clone(),
            ocean_floor_wg,
            state_facts: BTreeMap::new(),
            survival: BTreeMap::new(),
        };
        let ore_attempt = plan_feature_attempt(
            assets,
            &ore_region,
            "minecraft:ore_iron",
            [8, 20, 8],
            ExtFeatureRandom::legacy(4242),
        )
        .expect("witnessed ore_iron plan must succeed");
        assert_eq!(ore_attempt.outcome, AttemptOutcome::Completed(true));
        let ore_plan = ore_attempt.clip(0, 0).expect("clip(0, 0)");
        assert!(!ore_plan.writes.is_empty(), "ore_iron must emit block writes in chunk (0, 0)");
        let iron_ore = block_id("minecraft:iron_ore");
        assert!(ore_plan.writes.iter().all(|w| w.flags == 0 && w.state_id == iron_ore && w.before == stone));

        // 2. Witnessed plan_feature_attempt on minecraft:end_gateway_return -> 45 blocks + exact GatewayIntent
        let empty_00 = DecodedChunk::empty(0, 0);
        let gw_region = ExtRegion {
            stamp,
            min_y: MIN_Y,
            max_y_exclusive: MAX_Y_EXCLUSIVE,
            chunks: BTreeMap::from([((0, 0), &empty_00)]),
            writable_chunks: BTreeSet::from([(0, 0)]),
            ocean_floor_wg: BTreeMap::new(),
            state_facts: BTreeMap::new(),
            survival: BTreeMap::new(),
        };
        let gw_attempt = plan_feature_attempt(
            assets,
            &gw_region,
            "minecraft:end_gateway_return",
            [8, 64, 8],
            ExtFeatureRandom::legacy(100),
        )
        .expect("witnessed end_gateway_return plan must succeed");
        assert_eq!(gw_attempt.outcome, AttemptOutcome::Completed(true));
        let gw_plan = gw_attempt.clip(0, 0).expect("clip");
        assert_eq!(gw_plan.writes.len(), 45, "end_gateway writes a 3x5x3 box (45 blocks)");
        let gateway_id = block_id("minecraft:end_gateway");
        assert!(gw_plan.writes.iter().any(|w| w.pos == [8, 64, 8] && w.state_id == gateway_id));
        assert_eq!(
            gw_plan.gateways,
            vec![GatewayIntent {
                pos: [8, 64, 8],
                exit: [100, 50, 0],
                exact: true,
            }]
        );

        // 3. Witnessed plan_feature_attempt on minecraft:monster_room -> spawner + cobble/mossy + existing-spawner guard
        let mut dungeon_chunk = DecodedChunk::empty(0, 0);
        for y in 62..=68 {
            for z in 0..16 {
                for x in 0..16 {
                    dungeon_chunk.set_block(x, y, z, stone);
                }
            }
        }
        // Carve center interior + exactly 1 wall opening on +X regardless of hx in {2, 3}.
        for y in 64..=67 {
            for z in 6..=10 {
                for x in 6..=10 {
                    dungeon_chunk.set_block(x, y, z, air);
                }
            }
        }
        for y in 64..=65 {
            dungeon_chunk.set_block(11, y, 8, air);
            dungeon_chunk.set_block(12, y, 8, air);
        }
        let mut dungeon_facts = BTreeMap::from([
            (air, air_fact.clone()),
            (cave_air, air_fact.clone()),
            (stone, solid_fact.clone()),
            (cobble, solid_fact.clone()),
            (mossy, solid_fact.clone()),
            (spawner, solid_fact.clone()),
            (chest, solid_fact.clone()),
        ]);
        for facing in ["north", "south", "east", "west"] {
            if let Some(id) = resolve_block_state_id("minecraft:chest", &[("facing", facing)]) {
                dungeon_facts.insert(id, solid_fact.clone());
            }
        }
        let dungeon_region = ExtRegion {
            stamp,
            min_y: MIN_Y,
            max_y_exclusive: MAX_Y_EXCLUSIVE,
            chunks: BTreeMap::from([((0, 0), &dungeon_chunk)]),
            writable_chunks: BTreeSet::from([(0, 0)]),
            ocean_floor_wg: BTreeMap::new(),
            state_facts: dungeon_facts.clone(),
            survival: BTreeMap::new(),
        };
        let dungeon_attempt = plan_feature_attempt(
            assets,
            &dungeon_region,
            "minecraft:monster_room",
            [8, 64, 8],
            ExtFeatureRandom::legacy(555),
        )
        .expect("witnessed monster_room with 1 opening must succeed");
        assert_eq!(dungeon_attempt.outcome, AttemptOutcome::Completed(true));
        let dungeon_plan = dungeon_attempt.clip(0, 0).expect("clip");
        assert_eq!(dungeon_plan.spawners.len(), 1);
        assert_eq!(dungeon_plan.spawners[0].pos, [8, 64, 8]);
        assert!(matches!(
            dungeon_plan.spawners[0].entity_id.as_str(),
            "minecraft:skeleton" | "minecraft:zombie" | "minecraft:spider"
        ));
        assert!(dungeon_plan.writes.iter().any(|w| w.pos == [8, 64, 8] && w.state_id == spawner));
        assert!(dungeon_plan.writes.iter().any(|w| w.state_id == cobble || w.state_id == mossy));

        // Pre-existing spawner at center must fail closed (cannot assume fresh BaseSpawner NBT).
        let mut existing_spawner_chunk = dungeon_chunk.clone();
        existing_spawner_chunk.set_block(8, 64, 8, spawner);
        let existing_spawner_region = ExtRegion {
            stamp,
            min_y: MIN_Y,
            max_y_exclusive: MAX_Y_EXCLUSIVE,
            chunks: BTreeMap::from([((0, 0), &existing_spawner_chunk)]),
            writable_chunks: BTreeSet::from([(0, 0)]),
            ocean_floor_wg: BTreeMap::new(),
            state_facts: dungeon_facts,
            survival: BTreeMap::new(),
        };
        assert!(matches!(
            plan_feature_attempt(
                assets,
                &existing_spawner_region,
                "minecraft:monster_room",
                [8, 64, 8],
                ExtFeatureRandom::legacy(555),
            ),
            Err(ExtFeatureError::MissingContext(msg)) if msg.contains("existing center spawner")
        ));

        // 4. Direct stage_feature & stage_aquatic fail-closed BE/tick/unverified guards
        let mut stage_chunks = BTreeMap::from([((0, 0), DecodedChunk::empty(0, 0))]);
        let staged = BTreeMap::new();
        let mut rng = WorldgenRandom::from_seed(123);
        let gw_delayed_cfg = &assets.registries["feature"]["minecraft:end_gateway_delayed"];
        assert!(matches!(
            stage_feature(assets, &stage_chunks, &staged, &mut rng, gw_delayed_cfg, [8, 64, 8]),
            Err(ExtFeatureError::MissingContext(msg)) if msg.contains("native BE/tick/template ownership")
        ));
        let gw_return_cfg = &assets.registries["feature"]["minecraft:end_gateway_return"];
        assert!(matches!(
            stage_feature(assets, &stage_chunks, &staged, &mut rng, gw_return_cfg, [8, 64, 8]),
            Err(ExtFeatureError::MissingContext(msg)) if msg.contains("native BE/tick/template ownership")
        ));
        let monster_cfg = &assets.registries["feature"]["minecraft:monster_room"];
        assert!(matches!(
            stage_feature(assets, &stage_chunks, &staged, &mut rng, monster_cfg, [8, 64, 8]),
            Err(ExtFeatureError::MissingContext(_))
        ));

        // stage_aquatic with schedule_tick=true -> TickIntent rejected by finish_staged_plan!
        let sand = block_id("minecraft:sand");
        let water = block_id("minecraft:water");
        let seagrass = block_id("minecraft:seagrass");
        let dandelion = block_id("minecraft:dandelion");
        if let Some(chunk) = stage_chunks.get_mut(&(0, 0)) {
            chunk.set_block(8, 50, 8, sand);
            chunk.set_block(8, 51, 8, water);
        }
        let tick_aquatic_cfg = serde_json::json!({
            "type": "minecraft:simple_block",
            "to_place": {"id": "minecraft:seagrass"},
            "schedule_tick": true
        });
        assert!(matches!(
            stage_aquatic(assets, &stage_chunks, &staged, &mut rng, &tick_aquatic_cfg, [8, 51, 8], seagrass),
            Err(ExtFeatureError::MissingContext(msg)) if msg.contains("native BE/tick/template ownership")
        ));
        // stage_aquatic on non-aquatic block -> UnverifiedFeature!
        assert!(matches!(
            stage_aquatic(assets, &stage_chunks, &staged, &mut rng, &tick_aquatic_cfg, [8, 51, 8], dandelion),
            Err(ExtFeatureError::UnverifiedFeature(_))
        ));

        // 5. Stale / OOB / Unwritable / Unverified-branch negative guards
        let zero_epoch_region = ExtRegion {
            stamp: ExtStamp {
                world_epoch: 0,
                region_revision: 1,
                attempt_id: 1,
            },
            min_y: MIN_Y,
            max_y_exclusive: MAX_Y_EXCLUSIVE,
            chunks: BTreeMap::from([((0, 0), &empty_00)]),
            writable_chunks: BTreeSet::from([(0, 0)]),
            ocean_floor_wg: BTreeMap::new(),
            state_facts: BTreeMap::new(),
            survival: BTreeMap::new(),
        };
        assert_eq!(
            plan_feature_attempt(assets, &zero_epoch_region, "minecraft:end_island", [8, 64, 8], ExtFeatureRandom::legacy(1))
                .expect_err("world_epoch=0 must fail with Stale"),
            ExtFeatureError::Stale
        );

        let zero_attempt_region = ExtRegion {
            stamp: ExtStamp {
                world_epoch: 1,
                region_revision: 1,
                attempt_id: 0,
            },
            min_y: MIN_Y,
            max_y_exclusive: MAX_Y_EXCLUSIVE,
            chunks: BTreeMap::from([((0, 0), &empty_00)]),
            writable_chunks: BTreeSet::from([(0, 0)]),
            ocean_floor_wg: BTreeMap::new(),
            state_facts: BTreeMap::new(),
            survival: BTreeMap::new(),
        };
        assert_eq!(
            plan_feature_attempt(assets, &zero_attempt_region, "minecraft:end_island", [8, 64, 8], ExtFeatureRandom::legacy(1))
                .expect_err("attempt_id=0 must fail with Stale"),
            ExtFeatureError::Stale
        );

        let wrong_coord_chunk = DecodedChunk::empty(1, 0);
        let mismatched_chunk_region = ExtRegion {
            stamp,
            min_y: MIN_Y,
            max_y_exclusive: MAX_Y_EXCLUSIVE,
            chunks: BTreeMap::from([((0, 0), &wrong_coord_chunk)]),
            writable_chunks: BTreeSet::from([(0, 0)]),
            ocean_floor_wg: BTreeMap::new(),
            state_facts: BTreeMap::new(),
            survival: BTreeMap::new(),
        };
        assert_eq!(
            plan_feature_attempt(assets, &mismatched_chunk_region, "minecraft:end_island", [8, 64, 8], ExtFeatureRandom::legacy(1))
                .expect_err("mismatched chunk key/coord must fail with Stale"),
            ExtFeatureError::Stale
        );

        let inverted_y_region = ExtRegion {
            stamp,
            min_y: 64,
            max_y_exclusive: 64,
            chunks: BTreeMap::from([((0, 0), &empty_00)]),
            writable_chunks: BTreeSet::from([(0, 0)]),
            ocean_floor_wg: BTreeMap::new(),
            state_facts: BTreeMap::new(),
            survival: BTreeMap::new(),
        };
        assert_eq!(
            plan_feature_attempt(assets, &inverted_y_region, "minecraft:end_island", [8, 64, 8], ExtFeatureRandom::legacy(1))
                .expect_err("min_y >= max_y_exclusive must fail with Stale"),
            ExtFeatureError::Stale
        );

        let readonly_region = ExtRegion {
            stamp,
            min_y: MIN_Y,
            max_y_exclusive: MAX_Y_EXCLUSIVE,
            chunks: BTreeMap::from([((0, 0), &empty_00)]),
            writable_chunks: BTreeSet::new(),
            ocean_floor_wg: BTreeMap::new(),
            state_facts: BTreeMap::new(),
            survival: BTreeMap::new(),
        };
        assert!(matches!(
            plan_feature_attempt(assets, &readonly_region, "minecraft:end_gateway_delayed", [8, 64, 8], ExtFeatureRandom::legacy(1)),
            Err(ExtFeatureError::MissingContext(msg)) if msg.contains("write permission")
        ));

        // OOB height in plan_feature_attempt and stage_feature -> MissingContext
        assert!(matches!(
            plan_feature_attempt(assets, &gw_region, "minecraft:end_gateway_delayed", [8, 400, 8], ExtFeatureRandom::legacy(1)),
            Err(ExtFeatureError::MissingContext(_))
        ));
        assert!(matches!(
            stage_feature(assets, &stage_chunks, &staged, &mut rng, gw_delayed_cfg, [8, -100, 8]),
            Err(ExtFeatureError::MissingContext(_))
        ));

        // Unverified feature branch -> UnverifiedFeature
        assert!(matches!(
            plan_feature_attempt(assets, &gw_region, "minecraft:amethyst_geode", [8, 64, 8], ExtFeatureRandom::legacy(1)),
            Err(ExtFeatureError::UnverifiedFeature(_))
        ));
        assert!(matches!(
            plan_feature_attempt(assets, &gw_region, "minecraft:lake_lava", [8, 64, 8], ExtFeatureRandom::legacy(1)),
            Err(ExtFeatureError::UnverifiedFeature(_))
        ));
        let unverified_cfg = serde_json::json!({"type": "minecraft:geode"});
        assert!(matches!(
            stage_feature(assets, &stage_chunks, &staged, &mut rng, &unverified_cfg, [8, 64, 8]),
            Err(ExtFeatureError::UnverifiedFeature(_))
        ));

        // Unknown configured feature ID -> Invalid
        assert!(matches!(
            plan_feature_attempt(assets, &gw_region, "minecraft:nonexistent_feature", [8, 64, 8], ExtFeatureRandom::legacy(1)),
            Err(ExtFeatureError::Invalid(_))
        ));
    }

    #[test]
    fn s11n_worldgen_features_ext_nether_end_placement_bounds_263() {
        let (assets,_)=official_fixture();
        let stamp=ExtStamp{world_epoch:1,region_revision:2,attempt_id:3};
        let mut nether=DecodedChunk::empty(0,0);
        let netherrack=block_id("minecraft:netherrack");
        for y in 0..=12 {for x in 0..16 {for z in 0..16 {nether.set_block(x,y,z,netherrack);}}}
        let ocean_floor_wg=(0..16).flat_map(|x|(0..16).map(move|z|((x,z),13))).collect();
        let region=ExtRegion{stamp,min_y:0,max_y_exclusive:256,
            chunks:BTreeMap::from([((0,0),&nether)]),writable_chunks:BTreeSet::from([(0,0)]),
            ocean_floor_wg,state_facts:BTreeMap::new(),survival:BTreeMap::new()};
        let ore=plan_feature_attempt(assets,&region,"minecraft:ore_quartz",[8,2,8],ExtFeatureRandom::legacy(4242)).unwrap();
        let ore_again=plan_feature_attempt(assets,&region,"minecraft:ore_quartz",[8,2,8],ExtFeatureRandom::legacy(4242)).unwrap();
        let q=block_id("minecraft:nether_quartz_ore");
        let writes=ore.clip(0,0).unwrap().writes;
        assert!(!writes.is_empty());
        assert_eq!(writes,ore_again.clip(0,0).unwrap().writes);
        assert!(writes.iter().all(|w|w.before==netherrack&&w.state_id==q&&(0..256).contains(&w.pos[1])));
        let edge=plan_feature_attempt(assets,&region,"minecraft:ore_ancient_debris_large",[8,0,8],ExtFeatureRandom::legacy(4242)).unwrap();
        assert!(edge.clip(0,0).unwrap().writes.iter().all(|w|(0..256).contains(&w.pos[1])));
        let spring=plan_feature_attempt(assets,&region,"minecraft:spring_lava_nether",[8,255,8],ExtFeatureRandom::legacy(1)).unwrap();
        assert_eq!(spring.outcome,AttemptOutcome::Completed(false));
        assert!(spring.clip(0,0).unwrap().writes.is_empty());

        let air=DecodedChunk::empty(0,0);
        let end=ExtRegion{stamp,min_y:0,max_y_exclusive:256,
            chunks:BTreeMap::from([((0,0),&air)]),writable_chunks:BTreeSet::from([(0,0)]),
            ocean_floor_wg:BTreeMap::new(),state_facts:BTreeMap::new(),survival:BTreeMap::new()};
        let island=plan_feature_attempt(assets,&end,"minecraft:end_island",[8,0,8],ExtFeatureRandom::legacy(100)).unwrap();
        let island_again=plan_feature_attempt(assets,&end,"minecraft:end_island",[8,0,8],ExtFeatureRandom::legacy(100)).unwrap();
        let plan=island.clip(0,0).unwrap();
        assert!(!plan.writes.is_empty());
        assert_eq!(plan.writes,island_again.clip(0,0).unwrap().writes);
        assert!(plan.writes.iter().all(|w|w.pos[1]==0&&w.state_id==block_id("minecraft:end_stone")));
        let gateway=plan_feature_attempt(assets,&end,"minecraft:end_gateway_return",[8,255,8],ExtFeatureRandom::legacy(1)).unwrap();
        let gw=gateway.clip(0,0).unwrap();
        assert!(gw.writes.iter().all(|w|(253..256).contains(&w.pos[1])));
        assert!(gw.writes.iter().any(|w|w.pos==[8,255,8]&&w.state_id==block_id("minecraft:end_gateway")));
        assert_eq!(gw.gateways.len(),1);
        assert!(matches!(plan_feature_attempt(assets,&end,"minecraft:end_island",[8,256,8],ExtFeatureRandom::legacy(1)),Err(ExtFeatureError::MissingContext(_))));
        println!("S11N bounded local plans quartz={} bottom island={} top gateway={} actual writes",writes.len(),plan.writes.len(),gw.writes.len());
    }
}
