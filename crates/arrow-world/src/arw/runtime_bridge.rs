#![forbid(unsafe_code)]
//! Runtime bridge, NOT a storage migration/export implementation.
//! Archive id/epoch, native object generation, authoritative visibility,
//! reliable delivery receipts, registry validation and mutation receipts
//! are separate from offline archive decoding. No speculative live publish.
//! All integrations below are candidates from supplied sibling interfaces;
//! current tree/compile/live storage/network tests have not been run.

use std::{
    cmp::Ordering,collections::{BTreeMap,BTreeSet},
    fs::File,io::{Read},path::{Path,PathBuf},sync::{Arc,atomic::{AtomicU64,AtomicUsize,Ordering as AtomicOrdering},mpsc::{self,Receiver,SyncSender,TryRecvError,TrySendError}},
    thread::{self,JoinHandle},time::Duration,
};
use parking_lot::Mutex;
use sha2::{Digest,Sha256};
use crate::{
    anvil::{DecodedChunk,DecodedChunkSection,DecodedBlockSection,DecodedBiomeSection},
    map::{LoadedDimension,bake_decoded_dimension},
    mutable::BlockChangeRecord,
    types::{MIN_Y,SECTION_COUNT},
};
use super::{
    display_scene::{DisplayScene,DisplaySceneEntity,MacroDisplayRecord,live_anchor_chunk,validate_live,effective_view_blocks},
    container::{ArwChunkInput,ChunkBlockSectionInput,ChunkBiomeSectionInput,StreamCompressor,InternedBlockEntity},
    migrate::{AutoMigrateConfig,begin_generation_audit},
    wal::{RegionCoord,RegionWalWriter,WalOp,WalError,CompactionPlan,WalValidation,DirectorySync,FlushedRegionCut,BlockEntityNbtEncoding,decode_archive_block_entity,exact_state,region_arw_path,MAX_PAYLOAD},
};

#[derive(Debug,thiserror::Error)]
pub enum RuntimeBridgeError{
    #[error("invalid runtime storage or display input: {0}")] Invalid(&'static str),
    #[error("native ARW integration unavailable: {0}")] Integration(&'static str),
    #[error("archive decode rejected: {0}")] Archive(String),
    #[error("migration rejected: {0}")] Migration(String),
    #[error("world bake rejected: {0}")] World(String),
    #[error("WAL operation rejected or uncertain: {0}")] Wal(String),
    #[error("storage I/O: {0}")] Io(#[from] std::io::Error),
    #[error("bounded admission queue full")] Busy,
    #[error("owner closed")] Closed,
    #[error("stale generation, revision or receipt")] Stale,
}
type R<T>=Result<T,RuntimeBridgeError>;
fn invalid(s:&'static str)->RuntimeBridgeError{RuntimeBridgeError::Invalid(s)}
fn check(v:bool,s:&'static str)->R<()>{if v{Ok(())}else{Err(invalid(s))}}

pub type DisplayHandleId=u32;
type Chunk=(i32,i32);
/// Local resource-admission policy for the *normal* chunk square. Reject,
/// never silently truncate a native view radius larger than this bound.
/// Macro radii have NO arbitrary clamp; their finite geometry is indexed.
const MAX_NORMAL_VIEW_RADIUS:i32=256;
const MAX_IN_FLIGHT_DISPLAY_OPS:usize=1024; // local backpressure, not visibility radius
#[derive(Debug,Clone,Copy)]
pub struct MacroDisplayBound{
    pub id:DisplayHandleId,pub anchor_x:f64,pub anchor_z:f64,pub effective_radius_blocks:f64,
}
#[derive(Debug,Clone,Copy)]
struct Bounds{min_x:f64,min_z:f64,max_x:f64,max_z:f64}
impl Bounds{
    fn point(x:f64,z:f64)->Self{Self{min_x:x,min_z:z,max_x:x,max_z:z}}
    fn disk(m:MacroDisplayBound)->Self{let r=m.effective_radius_blocks;let px=(m.anchor_x.abs()+r+1.)*f64::EPSILON*4.;let pz=(m.anchor_z.abs()+r+1.)*f64::EPSILON*4.;Self{min_x:m.anchor_x-r-px,min_z:m.anchor_z-r-pz,max_x:m.anchor_x+r+px,max_z:m.anchor_z+r+pz}}
    fn union(self,o:Self)->Self{Self{min_x:self.min_x.min(o.min_x),min_z:self.min_z.min(o.min_z),max_x:self.max_x.max(o.max_x),max_z:self.max_z.max(o.max_z)}}
    fn distance(self,x:f64,z:f64)->f64{
        let dx=if x<self.min_x{self.min_x-x}else if x>self.max_x{x-self.max_x}else{0.};
        let dz=if z<self.min_z{self.min_z-z}else if z>self.max_z{z-self.max_z}else{0.};
        dx.hypot(dz)
    }
}
#[derive(Debug)]
struct MacroNode{disk_bounds:Bounds,anchor_bounds:Bounds,child:Option<(usize,usize)>,range:std::ops::Range<usize>}
#[derive(Debug,Default)]
struct MacroIndex{entries:Vec<MacroDisplayBound>,nodes:Vec<MacroNode>,root:Option<usize>}
impl MacroIndex{
    fn build(mut entries:Vec<MacroDisplayBound>)->Self{
        fn rec(a:&mut[MacroDisplayBound],offset:usize,nodes:&mut Vec<MacroNode>)->usize{
            let first=a[0];let(mut disks,mut anchors)=(Bounds::disk(first),Bounds::point(first.anchor_x,first.anchor_z));
            for &m in &a[1..]{disks=disks.union(Bounds::disk(m));anchors=anchors.union(Bounds::point(m.anchor_x,m.anchor_z));}
            let at=nodes.len();nodes.push(MacroNode{disk_bounds:disks,anchor_bounds:anchors,child:None,range:offset..offset+a.len()});
            if a.len()>8{
                let split_x=anchors.max_x-anchors.min_x>=anchors.max_z-anchors.min_z;
                a.sort_unstable_by(|p,q|{let c=if split_x{p.anchor_x.total_cmp(&q.anchor_x)}else{p.anchor_z.total_cmp(&q.anchor_z)};
                    if c==Ordering::Equal{p.id.cmp(&q.id)}else{c}});
                let n=a.len()/2;let(l,r)=a.split_at_mut(n);let left=rec(l,offset,nodes);let right=rec(r,offset+n,nodes);
                nodes[at].child=Some((left,right));
            }at
        }
        let mut nodes=Vec::new();let root=if entries.is_empty(){None}else{Some(rec(&mut entries,0,&mut nodes))};
        Self{entries,nodes,root}
    }
    fn query(&self,x:f64,z:f64,view:f64)->BTreeSet<DisplayHandleId>{
        let mut found=BTreeSet::new();let Some(root)=self.root else{return found;};let mut stack=vec![root];
        while let Some(n)=stack.pop(){let n=&self.nodes[n];
            // Union of actual-radius disk AABBs OR anchors within player
            // view radius. Broad phase may overinclude but never under-cull.
            if n.disk_bounds.distance(x,z)>0.&&n.anchor_bounds.distance(x,z)>view{continue;}
            if let Some((l,r))=n.child{stack.push(r);stack.push(l);}else{
                for m in &self.entries[n.range.clone()]{
                    if (x-m.anchor_x).hypot(z-m.anchor_z)<=view.max(m.effective_radius_blocks){found.insert(m.id);}
                }
            }
        }found
    }
}
/// Static root-display handles; each root includes its passenger tree. Native
/// allocation maps handles to entity IDs/generations and budgets actual
/// passenger/packet/byte cost (not just number of roots).
#[derive(Debug)]
pub struct DisplaySpatialIndex{
    pub generation:u64,
    chunk_buckets:BTreeMap<Chunk,Vec<DisplayHandleId>>,
    macro_entries:Vec<MacroDisplayBound>,
    entities:Vec<DisplaySceneEntity>,
    macros:MacroIndex,
}
impl DisplaySpatialIndex{
    pub fn from_scene(scene:DisplayScene,generation:u64)->R<Self>{
        check(generation!=0,"display index generation")?;
        let mut roots=Vec::new();let mut seen=BTreeSet::new();
        fn validate_tree(e:&DisplaySceneEntity,seen:&mut BTreeSet<[u8;16]>)->R<()>{
            validate_live(e).map_err(|x|RuntimeBridgeError::Archive(format!("{x:?}")))?;
            let mut work=vec![e];while let Some(v)=work.pop(){
                if let Some(u)=v.uuid{check(seen.insert(u),"duplicate display UUID")?;}
                work.extend(v.passengers.iter());
            }Ok(())
        }
        for (anchor,items) in scene.chunk_buckets{
            for e in items{validate_tree(&e,&mut seen)?;check(live_anchor_chunk(&e)==Some(anchor),"display bucket anchor")?;roots.push(e);}
        }
        for MacroDisplayRecord{anchor_chunk,effective_view_blocks:stored,entity} in scene.macro_displays{
            validate_tree(&entity,&mut seen)?;
            let computed=effective_view_blocks(&entity);
            // Bound is a versioned derived value; refuse stale derivation rather
            // than silently shrink an archived radius during reclassification.
            check(live_anchor_chunk(&entity)==Some(anchor_chunk)&&stored.is_finite()&&stored.to_bits()==computed.to_bits(),"invalid/stale macro archive bound")?;
            roots.push(entity);
        }
        // Reclassification from *validated* live roots prevents a malformed
        // on-disk bucket from hiding a macro display. Invalid archival records
        // remain losslessly archiveable but never mount as live entities.
        let scene=DisplayScene::from_entities(roots);
        let mut chunk_buckets=BTreeMap::new();let mut macro_entries=Vec::new();let mut entities=Vec::new();
        for(anchor,items)in scene.chunk_buckets{
            let mut handles=Vec::with_capacity(items.len());for e in items{
                let id=u32::try_from(entities.len()).map_err(|_|invalid("display handle overflow"))?;
                handles.push(id);entities.push(e);
            }chunk_buckets.insert(anchor,handles);
        }
        for m in scene.macro_displays{
            let id=u32::try_from(entities.len()).map_err(|_|invalid("display handle overflow"))?;
            let r=f64::from(m.effective_view_blocks);let(x,z)=(m.entity.pos.x,m.entity.pos.z);
            check(x.is_finite()&&z.is_finite()&&r.is_finite()&&r>=0.,"macro live bounds")?;
            macro_entries.push(MacroDisplayBound{id,anchor_x:x,anchor_z:z,effective_radius_blocks:r});entities.push(m.entity);
        }
        let macros=MacroIndex::build(macro_entries.clone());
        Ok(Self{generation,chunk_buckets,macro_entries,entities,macros})
    }
    pub fn entity(&self,id:DisplayHandleId)->Option<&DisplaySceneEntity>{self.entities.get(id as usize)}
    pub fn len(&self)->usize{self.entities.len()}
    pub fn is_empty(&self)->bool{self.entities.is_empty()}
    pub fn macro_entries(&self)->&[MacroDisplayBound]{&self.macro_entries}
    pub fn chunk_bucket(&self,c:Chunk)->&[DisplayHandleId]{self.chunk_buckets.get(&c).map(Vec::as_slice).unwrap_or(&[])}
}

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
struct Rect{x0:i64,z0:i64,x1:i64,z1:i64}
impl Rect{
    fn at(x:i32,z:i32,r:i32)->Self{let(x,z,r)=(i64::from(x),i64::from(z),i64::from(r));Self{x0:(x-r).max(i64::from(i32::MIN)),z0:(z-r).max(i64::from(i32::MIN)),x1:(x+r).min(i64::from(i32::MAX)),z1:(z+r).min(i64::from(i32::MAX))}}
    fn valid(self)->bool{self.x0<=self.x1&&self.z0<=self.z1}
    fn visit(self,f:&mut impl FnMut(Chunk)){if self.valid(){for x in self.x0..=self.x1{for z in self.z0..=self.z1{f((x as i32,z as i32));}}}}
    fn minus(self,o:Option<Self>,mut f:impl FnMut(Chunk)){
        let Some(o)=o else{self.visit(&mut f);return;};
        let i=Self{x0:self.x0.max(o.x0),z0:self.z0.max(o.z0),x1:self.x1.min(o.x1),z1:self.z1.min(o.z1)};
        if !i.valid(){self.visit(&mut f);return;}
        // Four nonoverlapping strips; O(changed chunks), even for radius
        // changes/large teleports. No scan of unchanged square.
        for r in [Self{x1:i.x0-1,..self},Self{x0:i.x1+1,..self},
            Self{x0:i.x0,x1:i.x1,z1:i.z0-1,..self},Self{x0:i.x0,x1:i.x1,z0:i.z1+1,..self}]{r.visit(&mut f);}
    }
}
fn player_chunk(v:f64)->R<i32>{
    let c=(v/16.).floor();check(c.is_finite()&&c>=f64::from(i32::MIN)&&c<=f64::from(i32::MAX),"player chunk coordinate")?;Ok(c as i32)
}
#[derive(Debug,Clone,Default,PartialEq,Eq)]
pub struct DisplayViewDelta{pub to_spawn:Vec<DisplayHandleId>,pub to_despawn:Vec<DisplayHandleId>}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum DisplayOp{Spawn,Despawn}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct DisplayTicket{pub viewer_generation:u64,pub index_generation:u64,pub sequence:u64,pub id:DisplayHandleId,pub op:DisplayOp}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum DisplayReceipt{
    // Native reports only a reliably published ordered operation (or actual
    // delivery ACK), not a dropped visual enqueue or provisional admission.
    Published(DisplayTicket),
    Rejected(DisplayTicket),
}
#[derive(Debug)]
pub struct PlayerDisplayTracker{
    viewer_generation:u64,index_generation:u64,sequence:u64,rect:Option<Rect>,
    macro_desired:BTreeSet<DisplayHandleId>,desired:BTreeSet<DisplayHandleId>,published:BTreeSet<DisplayHandleId>,
    queued_spawn:BTreeSet<DisplayHandleId>,queued_despawn:BTreeSet<DisplayHandleId>,
    in_flight:BTreeMap<DisplayHandleId,DisplayTicket>,faulted:bool,
}
impl PlayerDisplayTracker{
    pub fn new(viewer_generation:u64,index_generation:u64)->R<Self>{
        check(viewer_generation!=0&&index_generation!=0,"display generation")?;
        Ok(Self{viewer_generation,index_generation,sequence:0,rect:None,macro_desired:BTreeSet::new(),desired:BTreeSet::new(),published:BTreeSet::new(),
            queued_spawn:BTreeSet::new(),queued_despawn:BTreeSet::new(),in_flight:BTreeMap::new(),faulted:false})
    }
    pub fn faulted(&self)->bool{self.faulted}
    pub fn published(&self,id:DisplayHandleId)->bool{self.published.contains(&id)}
    pub fn pending_ticket(&self,id:DisplayHandleId)->Option<DisplayTicket>{self.in_flight.get(&id).copied()}
    pub fn ticket_still_needed(&self,t:DisplayTicket)->bool{!self.faulted&&self.pending_ticket(t.id)==Some(t)&&match t.op{DisplayOp::Spawn=>self.desired.contains(&t.id)&&!self.published.contains(&t.id),DisplayOp::Despawn=>!self.desired.contains(&t.id)&&self.published.contains(&t.id)}}
    fn reconcile(&mut self,id:DisplayHandleId,d:&mut DisplayViewDelta){
        let want=self.desired.contains(&id);let sent=self.published.contains(&id);
        if !want||sent{self.queued_spawn.remove(&id);}
        if want||!sent{self.queued_despawn.remove(&id);}
        if self.in_flight.contains_key(&id){return;}
        if want&&!sent&&self.queued_spawn.insert(id){d.to_spawn.push(id);}
        if !want&&sent&&self.queued_despawn.insert(id){d.to_despawn.push(id);}
    }
    pub fn try_update_player_view(&mut self,index:&DisplaySpatialIndex,x:f64,z:f64,r:i32)->R<DisplayViewDelta>{
        if self.faulted||index.generation!=self.index_generation{return Err(RuntimeBridgeError::Stale);}
        check((0..=MAX_NORMAL_VIEW_RADIUS).contains(&r),"normal view radius admission")?;
        let rect=Rect::at(player_chunk(x)?,player_chunk(z)?,r);
        let mut add=Vec::new();let mut remove=Vec::new();
        rect.minus(self.rect,|c|add.extend_from_slice(index.chunk_bucket(c)));
        if let Some(old)=self.rect{old.minus(Some(rect),|c|remove.extend_from_slice(index.chunk_bucket(c)));}
        let macros=index.macros.query(x,z,f64::from(r)*16.);
        add.extend(macros.difference(&self.macro_desired).copied());remove.extend(self.macro_desired.difference(&macros).copied());
        self.rect=Some(rect);self.macro_desired=macros;
        let mut delta=DisplayViewDelta::default();
        for id in remove{self.desired.remove(&id);self.reconcile(id,&mut delta);}
        for id in add{self.desired.insert(id);self.reconcile(id,&mut delta);}
        Ok(delta)
    }
    /// Compatibility API. Failure latches fault; native must stop publishing
    /// and close/rebind this viewer. Use the Result variant on live paths.
    /// Delta is INTENT only; never directly send all returned roots.
    pub fn update_player_view(&mut self,index:&DisplaySpatialIndex,player_x:f64,player_z:f64,chunk_view_radius:i32)->DisplayViewDelta{
        match self.try_update_player_view(index,player_x,player_z,chunk_view_radius){Ok(d)=>d,Err(_)=>{self.faulted=true;DisplayViewDelta::default()}}
    }
    fn drain(&mut self,op:DisplayOp,max:usize)->R<Vec<DisplayTicket>>{
        if self.faulted{return Err(RuntimeBridgeError::Stale);}
        let q=match op{DisplayOp::Spawn=>&mut self.queued_spawn,DisplayOp::Despawn=>&mut self.queued_despawn};
        let n=max.min(q.len()).min(MAX_IN_FLIGHT_DISPLAY_OPS.saturating_sub(self.in_flight.len()));self.sequence.checked_add(u64::try_from(n).map_err(|_|invalid("ticket count"))?).ok_or(RuntimeBridgeError::Stale)?;
        let ids:Vec<_>=q.iter().take(n).copied().collect();let mut out=Vec::with_capacity(n);
        for id in ids{q.remove(&id);self.sequence+=1;let t=DisplayTicket{viewer_generation:self.viewer_generation,index_generation:self.index_generation,sequence:self.sequence,id,op};
            self.in_flight.insert(id,t);out.push(t);}
        Ok(out)
    }
    pub fn drain_spawn_tickets(&mut self,max:usize)->R<Vec<DisplayTicket>>{self.drain(DisplayOp::Spawn,max)}
    pub fn drain_despawn_tickets(&mut self,max:usize)->R<Vec<DisplayTicket>>{self.drain(DisplayOp::Despawn,max)}
    /// IDs reserve in-flight tickets; use pending_ticket(id) to obtain token.
    /// Never means 'spawn sent'. A rejected admission must return its receipt.
    pub fn drain_spawn_batch(&mut self,max_entities:usize)->Vec<DisplayHandleId>{
        match self.drain_spawn_tickets(max_entities){Ok(v)=>v.into_iter().map(|t|t.id).collect(),Err(_)=>{self.faulted=true;vec![]}}
    }
    pub fn complete(&mut self,receipt:DisplayReceipt)->R<DisplayViewDelta>{
        let(t,ok)=match receipt{DisplayReceipt::Published(t)=>(t,true),DisplayReceipt::Rejected(t)=>(t,false)};
        if self.faulted||t.viewer_generation!=self.viewer_generation||t.index_generation!=self.index_generation||self.pending_ticket(t.id)!=Some(t){return Err(RuntimeBridgeError::Stale);}
        self.in_flight.remove(&t.id);
        if ok{match t.op{DisplayOp::Spawn=>{self.published.insert(t.id);},DisplayOp::Despawn=>{self.published.remove(&t.id);}}}
        let mut d=DisplayViewDelta::default();self.reconcile(t.id,&mut d);Ok(d)
    }
}
// Native must recheck desired state/current chunk delivery and world/session/
// native entity generations before scheduling each ticket; send passenger
// graph atomically or with ordered reliable receipts. If a spawn completed
// after leaving view, complete() queues a balancing despawn. If a despawn
// completes after reentry, it queues a fresh spawn. Unknown outcome requires
// disconnect/resync, not a guessed rejection. Tracker belongs to one session.

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum WorldStorageMode{AutoArw,ArwOnly,LegacyAnvilOnly}
#[derive(Debug,Clone)]
pub struct WorldStorageConfig{
    pub mode:WorldStorageMode,pub migrate:AutoMigrateConfig,pub wal_flush_interval_ms:u64,
    pub compaction_edit_threshold:usize,pub compaction_wal_bytes_threshold:u64,
}
impl Default for WorldStorageConfig{
    fn default()->Self{Self{mode:WorldStorageMode::AutoArw,migrate:AutoMigrateConfig::default(),
        wal_flush_interval_ms:1000,compaction_edit_threshold:10_000,compaction_wal_bytes_threshold:16*1024*1024}}
}

/// Bounded archive read helper for native pins. The trusted manifest and
/// external source/generation exclusion must establish path provenance first.
pub fn read_pinned_archive(path:&Path,expected_bytes:u64,expected_sha:[u8;32],max_bytes:u64)->R<Arc<[u8]>>{
    check(expected_bytes<=max_bytes,"archive byte admission")?;
    let f=File::open(path)?;let m=f.metadata()?;check(m.is_file()&&m.len()==expected_bytes,"archive file size")?;
    let end=expected_bytes.checked_add(1).ok_or_else(||invalid("archive size overflow"))?;
    let size=usize::try_from(expected_bytes).map_err(|_|invalid("archive host size"))?;
    let mut data=Vec::new();data.try_reserve_exact(size).map_err(|_|invalid("archive allocation"))?;
    f.take(end).read_to_end(&mut data)?;check(data.len()==size&&<[u8;32]>::from(Sha256::digest(&data))==expected_sha,"archive digest or changed file")?;
    Ok(Arc::from(data))
}
fn append_scene_roots(scene:DisplayScene,region:Option<(i32,i32)>,out:&mut Vec<DisplaySceneEntity>)->R<()>{
    fn in_region(anchor:Chunk,region:Option<(i32,i32)>)->bool{region.is_none_or(|r|(anchor.0.div_euclid(32),anchor.1.div_euclid(32))==r)}
    for(anchor,items)in scene.chunk_buckets{
        check(in_region(anchor,region),"display in wrong ARW region")?;
        for e in items{validate_live(&e).map_err(|x|RuntimeBridgeError::Archive(format!("{x:?}")))?;check(live_anchor_chunk(&e)==Some(anchor),"display anchor")?;out.push(e);}
    }
    for m in scene.macro_displays{
        check(in_region(m.anchor_chunk,region)&&live_anchor_chunk(&m.entity)==Some(m.anchor_chunk),"macro region/anchor")?;
        validate_live(&m.entity).map_err(|x|RuntimeBridgeError::Archive(format!("{x:?}")))?;let r=effective_view_blocks(&m.entity);check(r.is_finite()&&m.effective_view_blocks.to_bits()==r.to_bits(),"macro radius derivation")?;
        out.push(m.entity);
    }Ok(())
}
/// Concrete saved-generation bake. These are OBSERVED immutable archive
/// postimages, not an active WAL head, native read lease or publish permit.
/// Only the actual world owner can authorize installing a new live world.
pub struct SavedArwSnapshot{
    pub loaded:LoadedDimension,pub display_index:Arc<DisplaySpatialIndex>,
    pub generation:String,pub source_generation:String,pub manifest_sha256:[u8;32],pub source_fingerprint:[u8;32],
    pub stored_base_wal_seq:u64,
}
#[derive(Clone,Debug)]
pub struct SavedArwLoadLimits{
    pub max_chunks:usize,pub max_bake_cells:u64,pub max_raw_bytes:u64,
    pub max_member_bytes:u64,pub max_archive_bytes:u64,pub max_total_archive_bytes:u64,
}
impl Default for SavedArwLoadLimits{
    fn default()->Self{Self{max_chunks:1024,max_bake_cells:1024*24*4096,
        max_raw_bytes:1u64<<43,max_member_bytes:64u64<<30,max_archive_bytes:256u64<<20,
        max_total_archive_bytes:1u64<<40}}
}
static NEXT_SAVED_VIEW:AtomicU64=AtomicU64::new(0);

fn saved_block_section(s:ChunkBlockSectionInput,palette:&[u32])->R<DecodedBlockSection>{
    Ok(match s{
        ChunkBlockSectionInput::Uniform(i)=>DecodedBlockSection::Uniform(*palette.get(i).ok_or_else(||invalid("saved block palette index"))?),
        ChunkBlockSectionInput::Dense(v)=>{
            let mut out=Box::new([0u32;4096]);
            for (i,index)in v.iter().enumerate(){out[i] = *palette.get(*index).ok_or_else(||invalid("saved block palette index"))?;}
            DecodedBlockSection::Dense(out)
        }
    })
}
fn saved_biome_section(s:ChunkBiomeSectionInput,palette:&[String],registry:&BTreeMap<String,i32>)->R<DecodedBiomeSection>{
    let name=|i:usize| -> R<&str>{
        let name=palette.get(i).ok_or_else(||invalid("saved biome palette index"))?;
        check(registry.get(name).is_some_and(|id|*id>=0),"unknown exact saved biome")?;
        Ok(name)
    };
    Ok(match s{
        ChunkBiomeSectionInput::Uniform(i)=>DecodedBiomeSection::Uniform(name(i)?.to_owned()),
        ChunkBiomeSectionInput::Dense(v)=>{
            let mut names=Vec::new();let mut ids=BTreeMap::<usize,u8>::new();let mut indices=[0u8;64];
            for (i,global)in v.iter().copied().enumerate(){
                let local=if let Some(id)=ids.get(&global){*id}else{
                    let id=u8::try_from(names.len()).map_err(|_|invalid("saved biome palette capacity"))?;
                    names.push(name(global)?.to_owned());ids.insert(global,id);id
                };indices[i]=local;
            }
            if names.len()==1{DecodedBiomeSection::Uniform(names.pop().ok_or_else(||invalid("empty saved biome palette"))?)}
            else{DecodedBiomeSection::Paletted{palette:names,indices}}
        }
    })
}
fn saved_block_entities(cx:i32,cz:i32,records:Vec<InternedBlockEntity>,encoding:BlockEntityNbtEncoding)
    ->R<Vec<arrow_protocol::packets::chunk::BlockEntityData>>{
    use arrow_protocol::{NbtCompound,NbtTag};
    let mut rows=Vec::with_capacity(records.len());let mut seen=BTreeSet::new();
    for e in records{
        check(e.x.div_euclid(16)==cx&&e.z.div_euclid(16)==cz&&(-64..=319).contains(&e.y)
            &&seen.insert((e.x,e.y,e.z)),"saved block entity coordinate/duplicate")?;
        let mut row=decode_archive_block_entity(&e,encoding).map_err(walerr)?;
        // Exact externally interned coordinates/type were validated against
        // any embedded values. The existing native network projection needs
        // these fields even in payload encoding. It strips private storage
        // fields; the original archive NBT remains untouched on disk.
        row.insert("id",NbtTag::String(e.id));
        row.insert("x",NbtTag::Int(e.x));row.insert("y",NbtTag::Int(e.y));row.insert("z",NbtTag::Int(e.z));
        rows.push(NbtTag::Compound(row));
    }
    let count=rows.len();
    let root=NbtCompound::new().with("xPos",NbtTag::Int(cx)).with("zPos",NbtTag::Int(cz)).with("block_entities",NbtTag::List(rows));
    let report=crate::mutable::extract_block_entities_checked(&root);
    check(report.issues.is_empty()&&report.input_count==count&&report.entries.len()==count,"saved block entity native network projection")?;
    Ok(report.entries)
}
fn saved_chunk(c:ArwChunkInput,biomes:&BTreeMap<String,i32>,encoding:BlockEntityNbtEncoding)->R<DecodedChunk>{
    check(c.block_sections.len()==SECTION_COUNT&&c.biome_sections.len()==SECTION_COUNT,"saved full section profile")?;
    let states=c.block_palette.iter().map(|s|exact_state(s).map_err(walerr)).collect::<R<Vec<_>>>()?;
    let mut sections=Vec::with_capacity(SECTION_COUNT);
    for (bs,bm)in c.block_sections.into_iter().zip(c.biome_sections){
        sections.push(DecodedChunkSection{blocks:saved_block_section(bs,&states)?,
            biomes:saved_biome_section(bm,&c.biome_palette,biomes)?});
    }
    let sections=sections.try_into().map_err(|_|invalid("saved section count"))?;
    let entities=saved_block_entities(c.cx,c.cz,c.block_entities,encoding)?;
    // Recompute light/heightmaps/collision/wire via the existing actual bake
    // from verified terrain, never trust stale optional sidecar payloads.
    Ok(DecodedChunk{chunk_x:c.cx,chunk_z:c.cz,sections,inline_displays:Vec::new(),block_entities:entities})
}
pub fn load_saved_arw_snapshot(out:&Path,biome_registry:&BTreeMap<String,i32>,encoding:BlockEntityNbtEncoding,
    compression_threshold:Option<usize>,limits:&SavedArwLoadLimits,compressor:&dyn StreamCompressor)->R<SavedArwSnapshot>{
    check(arrow_protocol::generated::FROM_OFFICIAL_REPORTS,"official state registry required")?;
    check(!biome_registry.is_empty()&&biome_registry.len()<=65536&&limits.max_bake_cells>0,"saved snapshot registry/budget")?;
    let mut biome_ids=BTreeSet::new();
    check(biome_registry.iter().all(|(name,id)|!name.is_empty()&&*id>=0&&biome_ids.insert(*id)),"duplicate/invalid biome registry")?;
    let view=begin_generation_audit(out,limits.max_chunks,limits.max_raw_bytes,limits.max_member_bytes,
        limits.max_archive_bytes,limits.max_total_archive_bytes).map_err(|e|RuntimeBridgeError::Migration(e.to_string()))?;
    let m=view.manifest();
    let cells=(m.chunk_count as u64).checked_mul(SECTION_COUNT as u64*4096).ok_or_else(||invalid("saved bake cell budget overflow"))?;
    check(cells<=limits.max_bake_cells,"saved bake cell admission")?;
    let mut chunks=BTreeMap::new();let mut roots=Vec::new();let mut block_entities=0usize;
    for (i,record) in m.archives.iter().enumerate(){
        let decoded=view.read_archive(i,compressor).map_err(|e|RuntimeBridgeError::Migration(e.to_string()))?;
        let a=decoded.into_input().map_err(|e|RuntimeBridgeError::Archive(e.to_string()))?;
        check(a.section_min_y==MIN_Y.div_euclid(16)as i16&&usize::from(a.section_count)==SECTION_COUNT,"saved vertical profile")?;
        for c in a.chunks{
            let chunk=saved_chunk(c,biome_registry,encoding)?;
            let key=(chunk.chunk_x,chunk.chunk_z);
            check(!chunks.contains_key(&key),"duplicate saved chunk")?;
            block_entities=block_entities.checked_add(chunk.block_entities.len()).ok_or_else(||invalid("saved block entity count overflow"))?;
            chunks.insert(key,chunk);
        }
        if let Some(bytes)=a.display_scene_bytes{
            let scene=DisplayScene::decode(&bytes).map_err(|e|RuntimeBridgeError::Archive(e.to_string()))?;
            append_scene_roots(scene,record.region,&mut roots)?;
        }
    }
    check(chunks.len()==m.chunk_count&&block_entities==m.block_entity_count,"saved generation decoded inventory")?;
    let scene=DisplayScene::from_entities(roots);
    check(scene.total_entity_count()==m.display_count,"saved display inventory")?;
    // This is a globally unique process-local *preview* index incarnation,
    // not a fabricated authoritative world/WAL generation.
    let previous=NEXT_SAVED_VIEW.try_update(AtomicOrdering::AcqRel,AtomicOrdering::Acquire,|n|n.checked_add(1))
        .map_err(|_|invalid("saved view generation exhausted"))?;
    let index=Arc::new(DisplaySpatialIndex::from_scene(scene,previous+1)?);
    // The existing actual bake API accepts HashMap. Keep deterministic maps
    // internally and convert only at that required crate boundary.
    let biome_map=biome_registry.iter().map(|(name,id)|(name.clone(),*id)).collect();
    let loaded=bake_decoded_dimension(chunks.into_iter().collect(),Vec::new(),&biome_map,compression_threshold)
        .map_err(|e|RuntimeBridgeError::World(format!("{e:?}")))?;
    check(loaded.displays.is_empty()&&loaded.chunks.len()==m.chunk_count,"saved bake output inventory")?;
    view.verify_unchanged().map_err(|e|RuntimeBridgeError::Migration(e.to_string()))?;
    Ok(SavedArwSnapshot{loaded,display_index:index,generation:m.generation.clone(),source_generation:m.source_generation.clone(),
        manifest_sha256:view.manifest_sha256(),source_fingerprint:m.source_fingerprint,stored_base_wal_seq:m.base_wal_seq})
}

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct WalMutationPermit{pub world_epoch:u64,pub region:RegionCoord,pub native_revision:u64,pub nonce:u64}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct DurableWalReceipt{pub permit:WalMutationPermit,pub region_generation:u64,pub seq:u64}
/// Owner-side authorization prepares an immutable mutation permit; actor
/// claims it through a thread-safe generation/revision fence, exactly once.
/// An accepted in-memory edit is not an acknowledged durable edit until its
/// receipt arrives. Native must quarantine/reconcile unknown outcomes.
pub enum RegionOpenPlan{Existing,CreateFromVerifiedBase(Vec<u8>)}
pub trait WalRuntimeAuthority:Send+Sync{
    /// Requires exact active world generation, authorized mutable owner,
    /// canonical registered state and original native edit revision (if given).
    /// Must not mint a permit merely from client coordinates/state fields.
    fn prepare(&self,world_epoch:u64,region:RegionCoord,op:&WalOp,revision_hint:Option<u64>)->R<WalMutationPermit>;
    /// Actor-safe single-use claim binding the exact immutable op. Reject a
    /// stale world incarnation, replayed token, or mismatched edit.
    fn claim(&self,permit:WalMutationPermit,op:&WalOp)->R<()>;
    /// Check current epoch and native process exclusion before manifest I/O.
    fn verify_epoch(&self,world_epoch:u64)->R<()>;
    /// Never turn a corrupt/missing manifest or uncertain recovery into an
    /// empty replacement. Create only from a verified authoritative base and
    /// explicitly absent region under the native generation/process lease.
    fn region_open_plan(&self,world_epoch:u64,region:RegionCoord)->R<RegionOpenPlan>;
}

const MAX_PENDING_WAL_PERMITS:usize=65_536;
/// Concrete epoch-fenced WAL mutation authority. Binds single-use permits to
/// exact `(world_epoch, region, revision, WalOp)` values, enforces canonical
/// MC 26.3 block state validation, detects existing generation manifests on
/// disk, and refuses to synthesize unverified region base archives.
pub struct EpochWalAuthority{
    root:PathBuf,
    active_epoch:AtomicU64,
    next_nonce:AtomicU64,
    next_revision:AtomicU64,
    last_explicit_revision:AtomicU64,
    pending:Mutex<BTreeMap<u64,(WalMutationPermit,WalOp)>>,
    verified_bases:Mutex<BTreeMap<RegionCoord,Vec<u8>>>,
}
impl EpochWalAuthority{
    pub fn new(root:PathBuf,world_epoch:u64)->R<Self>{
        check(world_epoch!=0,"authority world epoch")?;
        Ok(Self{
            root,
            active_epoch:AtomicU64::new(world_epoch),
            next_nonce:AtomicU64::new(0),
            next_revision:AtomicU64::new(0),
            last_explicit_revision:AtomicU64::new(0),
            pending:Mutex::new(BTreeMap::new()),
            verified_bases:Mutex::new(BTreeMap::new()),
        })
    }
    pub fn active_epoch(&self)->u64{self.active_epoch.load(AtomicOrdering::Acquire)}
    /// Advance to a new world epoch and immediately invalidate all previously
    /// prepared permits so no stale writes can be claimed after epoch switch.
    pub fn advance_epoch(&self)->R<u64>{
        let prev=self.active_epoch.try_update(AtomicOrdering::AcqRel,AtomicOrdering::Acquire,|e|e.checked_add(1))
            .map_err(|_|RuntimeBridgeError::Stale)?;
        self.pending.lock().clear();
        Ok(prev+1)
    }
    pub fn register_verified_base(&self,region:RegionCoord,bytes:Vec<u8>)->R<()>{
        check(!bytes.is_empty(),"verified region base bytes")?;
        self.verified_bases.lock().insert(region,bytes);
        Ok(())
    }
    fn region_manifest_exists(&self,region:RegionCoord)->R<bool>{
        let path=self.root.join(format!("r.{}.{}.arw.g00000000000000000000.manifest",region.rx,region.rz));
        match std::fs::symlink_metadata(&path){
            Ok(meta)=>{
                check(meta.file_type().is_file(),"region manifest is not a regular file")?;
                Ok(true)
            }
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>Ok(false),
            Err(e)=>Err(RuntimeBridgeError::Io(e)),
        }
    }
}
impl WalRuntimeAuthority for EpochWalAuthority{
    fn verify_epoch(&self,world_epoch:u64)->R<()>{
        if world_epoch==0||self.active_epoch.load(AtomicOrdering::Acquire)!=world_epoch{
            return Err(RuntimeBridgeError::Stale);
        }
        Ok(())
    }
    fn prepare(&self,world_epoch:u64,region:RegionCoord,op:&WalOp,revision_hint:Option<u64>)->R<WalMutationPermit>{
        self.verify_epoch(world_epoch)?;
        op.validate(region).map_err(walerr)?;
        match op{
            WalOp::SetBlock{block_state,..}=>{exact_state(block_state).map_err(walerr)?;},
            WalOp::SetBlockBatch{palette,..}=>{for s in palette{exact_state(s).map_err(walerr)?;}}
            WalOp::SetBlockId{..}|WalOp::SetBlockIdBatch{..} | WalOp::CommitChunkDelta { .. }=>return Err(walerr(WalError::Invalid("integer WAL operation requires schema binding"))),
            WalOp::Checkpoint{..}=>return Err(walerr(WalError::Invalid("checkpoint reserved for compactor"))),
            WalOp::ReplaceChunkRaw{..}|WalOp::DeleteChunk{..}|WalOp::SetBlockEntity{..}
                |WalOp::RemoveBlockEntity{..}|WalOp::UpsertDisplay{..}|WalOp::RemoveDisplay{..}=>{}
        }
        let native_revision=match revision_hint{
            Some(rev)=>{
                if rev==0{return Err(RuntimeBridgeError::Stale);}
                self.last_explicit_revision.try_update(AtomicOrdering::AcqRel,AtomicOrdering::Acquire,|old|if rev>old{Some(rev)}else{None})
                    .map_err(|_|RuntimeBridgeError::Stale)?;
                rev
            }
            None=>{
                let prev=self.next_revision.try_update(AtomicOrdering::AcqRel,AtomicOrdering::Acquire,|n|n.checked_add(1))
                    .map_err(|_|RuntimeBridgeError::Stale)?;
                prev+1
            }
        };
        let prev_nonce=self.next_nonce.try_update(AtomicOrdering::AcqRel,AtomicOrdering::Acquire,|n|n.checked_add(1))
            .map_err(|_|RuntimeBridgeError::Stale)?;
        let nonce=prev_nonce+1;
        let permit=WalMutationPermit{world_epoch,region,native_revision,nonce};
        let mut pending=self.pending.lock();
        if pending.len()>=MAX_PENDING_WAL_PERMITS{return Err(RuntimeBridgeError::Busy);}
        pending.insert(nonce,(permit,op.clone()));
        Ok(permit)
    }
    fn claim(&self,permit:WalMutationPermit,op:&WalOp)->R<()>{
        self.verify_epoch(permit.world_epoch)?;
        let expected=self.pending.lock().remove(&permit.nonce);
        match expected{
            Some((stored_permit,stored_op)) if stored_permit==permit&&stored_op==*op=>Ok(()),
            _=>Err(RuntimeBridgeError::Stale),
        }
    }
    fn region_open_plan(&self,world_epoch:u64,region:RegionCoord)->R<RegionOpenPlan>{
        self.verify_epoch(world_epoch)?;
        if self.region_manifest_exists(region)?{
            return Ok(RegionOpenPlan::Existing);
        }
        let base=self.verified_bases.lock().get(&region).cloned()
            .ok_or(RuntimeBridgeError::Integration("no verified base archive registered for region"))?;
        Ok(RegionOpenPlan::CreateFromVerifiedBase(base))
    }
}
pub struct PendingWalWrite{pub permit:WalMutationPermit,rx:Receiver<R<DurableWalReceipt>>}
impl PendingWalWrite{
    pub fn try_complete(&self)->R<Option<DurableWalReceipt>>{match self.rx.try_recv(){Ok(r)=>r.map(Some),Err(TryRecvError::Empty)=>Ok(None),Err(TryRecvError::Disconnected)=>Err(RuntimeBridgeError::Wal("receipt channel closed; reconcile, do not retry".into()))}}
    /// Off tick owner: may wait for durable disk I/O.
    pub fn wait(self)->R<DurableWalReceipt>{self.rx.recv().map_err(|_|RuntimeBridgeError::Wal("receipt unknown; reconcile before retry".into()))?}
}
#[derive(Debug,Clone)]
pub struct RegionWalStats{pub generation:u64,pub durable_seq:u64,pub edit_count:usize,pub wal_bytes:u64,pub poisoned:bool,pub compaction_required:bool}
// The public transport fields are not authority by themselves. A receipt
// can only be constructed here from a writer-owned verified physical cut.
#[derive(Debug)]
pub struct RegionFlushReceipt{
    pub region:RegionCoord,pub generation:u64,pub durable_seq:u64,pub sha256_hex:String,
    world_epoch:u64,owner:Arc<()>,cut:FlushedRegionCut,
}
/// Opaque identity of the actual live storage actor. It is a verifier handle,
/// not a durable proof. Each coordinator mints its own token; even two actors
/// with coinciding UUID/epoch/region generations cannot exchange receipts.
#[derive(Clone,Debug)]
pub struct RegionFlushOwner{epoch:u64,token:Arc<()>}
impl RegionFlushOwner{
    pub fn verify_cut(&self,receipt:&RegionFlushReceipt,region:RegionCoord,generation:u64,min_seq:u64)->R<()>{
        if !Arc::ptr_eq(&self.token,&receipt.owner){return Err(RuntimeBridgeError::Stale);}
        receipt.verify_cut_fields(self.epoch,region,generation,min_seq)
    }
    /// Move-only receipt consumption for an exact physical durable sequence.
    /// The immutable returned evidence cannot be manufactured or cloned.
    pub fn consume_cut(&self,receipt:RegionFlushReceipt,region:RegionCoord,generation:u64,exact_seq:u64)->R<FlushedRegionCut>{
        self.verify_cut(&receipt,region,generation,exact_seq)?;
        if receipt.durable_seq!=exact_seq{return Err(RuntimeBridgeError::Stale);}
        Ok(receipt.cut)
    }
}
impl RegionFlushReceipt{
    fn from_cut(owner:&RegionFlushOwner,cut:FlushedRegionCut)->Self{
        Self{region:cut.region(),generation:cut.generation(),durable_seq:cut.durable_seq(),
            sha256_hex:hex_digest(cut.sha256()),world_epoch:owner.epoch,owner:owner.token.clone(),cut}
    }
    pub fn world_epoch(&self)->u64{self.world_epoch}
    pub fn wal_bytes(&self)->u64{self.cut.wal_bytes()}
    pub fn ack_bytes(&self)->u64{self.cut.ack_bytes()}
    pub fn manifest_sha256(&self)->[u8;32]{self.cut.manifest_sha256()}
    pub fn base_sha256(&self)->[u8;32]{self.cut.base_sha256()}
    /// Bind the caller's real outstanding owner/generation/cut. Public
    /// transport field changes cannot fabricate a matching private witness.
    fn verify_cut_fields(&self,world_epoch:u64,region:RegionCoord,generation:u64,min_seq:u64)->R<()>{
        if world_epoch==0||self.world_epoch!=world_epoch||self.region!=region||self.generation!=generation
            || self.durable_seq<min_seq||self.region!=self.cut.region()||self.generation!=self.cut.generation()
            || self.durable_seq!=self.cut.durable_seq()||self.sha256_hex!=hex_digest(self.cut.sha256()){
            return Err(RuntimeBridgeError::Stale);
        }Ok(())
    }
}
fn hex_digest(d:[u8;32])->String{
    const HEX:&[u8;16]=b"0123456789abcdef";
    let mut s=String::with_capacity(64);for b in d{s.push(char::from(HEX[(b>>4)as usize]));s.push(char::from(HEX[(b&15)as usize]));}s
}
#[derive(Debug,Default)]
pub struct FlushReport{pub regions:Vec<RegionFlushReceipt>}
#[derive(Clone)]
pub struct RegionCompactionTicket{region:RegionCoord,plan:Arc<CompactionPlan>,base_path:PathBuf}
impl RegionCompactionTicket{
    pub fn region(&self)->RegionCoord{self.region}
    pub fn plan(&self)->&CompactionPlan{&self.plan}
    pub fn base_path(&self)->&Path{&self.base_path}
}
#[derive(Debug,Clone,Copy)]
pub struct CompactionAck{pub region:RegionCoord,pub generation:u64,pub durable_seq:u64}
fn edit_weight(op:&WalOp)->usize{match op{WalOp::SetBlockBatch{edits,..}|WalOp::SetBlockIdBatch{edits,..}=>edits.len(),WalOp::Checkpoint{..}=>0,_=>1}}
fn walerr(e:impl std::fmt::Debug)->RuntimeBridgeError{RuntimeBridgeError::Wal(format!("{e:?}"))}
fn local_edit_valid(lx:u8,y:i16,lz:u8)->R<()>{
    check(lx<16&&lz<16,"local block coordinate")?;
    let y=i64::from(y);let min=i64::from(MIN_Y);let max=min+(SECTION_COUNT as i64)*16;
    check(y>=min&&y<max,"block y outside runtime profile")
}
#[derive(Debug,Clone,Copy)]
pub struct WalQueueLimits{pub command_capacity:usize,pub queued_bytes:usize,pub max_compaction_bytes:usize}
impl Default for WalQueueLimits{
    fn default()->Self{Self{command_capacity:256,queued_bytes:512*1024*1024,max_compaction_bytes:256*1024*1024}}
}
struct QueueCharge{used:Arc<AtomicUsize>,bytes:usize}
impl QueueCharge{
    fn acquire(used:&Arc<AtomicUsize>,n:usize,cap:usize)->R<Self>{
        check(n<=cap,"WAL queue item byte admission")?;
        used.try_update(AtomicOrdering::AcqRel,AtomicOrdering::Acquire,|old|old.checked_add(n).filter(|v|*v<=cap)).map_err(|_|RuntimeBridgeError::Busy)?;
        Ok(Self{used:used.clone(),bytes:n})
    }
}
impl Drop for QueueCharge{fn drop(&mut self){self.used.fetch_sub(self.bytes,AtomicOrdering::AcqRel);}}
fn add_size(a:usize,b:usize)->R<usize>{a.checked_add(b).ok_or_else(||invalid("WAL size overflow"))}
fn mul_size(a:usize,b:usize)->R<usize>{a.checked_mul(b).ok_or_else(||invalid("WAL size overflow"))}
/// W4 encoded payload cap and a conservative retained owned-memory charge.
/// Account actual String/Vec capacities and palette expansion, not just op
/// count or the small wire index representation.
fn op_charge(region:RegionCoord,op:&WalOp)->R<usize>{
    op.validate(region).map_err(walerr)?;
    let(wire,mem)=match op{
        WalOp::SetBlock{block_state,..}=>(add_size(16,block_state.len())?,add_size(256,mul_size(2,block_state.capacity())?)?),
        WalOp::SetBlockBatch{palette,edits,..}=>{
            let mut wire=16usize;
            let mut mem=add_size(256,mul_size(palette.capacity(),std::mem::size_of::<String>())?)?;
            mem=add_size(mem,mul_size(edits.capacity(),std::mem::size_of::<(u8,i16,u8,u16)>())?)?;
            for s in palette{wire=add_size(wire,add_size(4,s.len())?)?;mem=add_size(mem,add_size(64,s.capacity())?)?;}
            wire=add_size(wire,mul_size(edits.len(),6)?)?;
            for &(_,_,_,i) in edits{let s=palette.get(usize::from(i)).ok_or_else(||invalid("WAL palette index"))?;
                mem=add_size(mem,add_size(160,s.len())?)?;}
            (wire,mem)
        }
        // Exact payload framing from wal::payload and conservative owned
        // capacities for all data mutations. Admission does not confer
        // mutation authority: the real owner still prepares and claims the
        // precise operation, and public callers currently expose block edits.
        WalOp::ReplaceChunkRaw{chunk_blob,..}=>(add_size(12,chunk_blob.len())?,
            add_size(256,mul_size(2,chunk_blob.capacity())?)?),
        WalOp::DeleteChunk{..}=>(8,256),
        WalOp::SetBlockEntity{id,nbt_bytes,..}=>(add_size(28,add_size(id.len(),nbt_bytes.len())?)?,
            add_size(256,mul_size(2,add_size(id.capacity(),nbt_bytes.capacity())?)?)?),
        WalOp::RemoveBlockEntity{..}=>(20,256),
        WalOp::UpsertDisplay{entity_bytes,..}=>(add_size(20,entity_bytes.len())?,
            add_size(256,mul_size(2,entity_bytes.capacity())?)?),
        WalOp::RemoveDisplay{..}=>(16,256),
        WalOp::SetBlockId{..}|WalOp::SetBlockIdBatch{..} | WalOp::CommitChunkDelta { .. }=>return Err(walerr(WalError::Invalid("integer WAL operation requires schema binding"))),
        WalOp::Checkpoint{..}=>return Err(walerr(WalError::Invalid("checkpoint reserved for compactor"))),
    };
    check(wire<=MAX_PAYLOAD,"WAL payload limit")?;add_size(mem,add_size(wire,17)?)
}
enum WalCommand{
    Append(WalMutationPermit,WalOp,QueueCharge,SyncSender<R<DurableWalReceipt>>),
    Flush(SyncSender<R<FlushReport>>),
    Begin(RegionCoord,SyncSender<R<RegionCompactionTicket>>),
    Commit(RegionCompactionTicket,Vec<u8>,QueueCharge,SyncSender<R<CompactionAck>>),
    Abort(RegionCompactionTicket,SyncSender<R<()>>),
    Stop(SyncSender<R<FlushReport>>),
}
struct WalActor{
    root:PathBuf,world_epoch:u64,flush_owner:RegionFlushOwner,authority:Arc<dyn WalRuntimeAuthority>,validation:Arc<dyn WalValidation>,durability:Arc<dyn DirectorySync>,
    // Actor alone owns this registry. The Mutex protects ONLY moving a slot
    // in/out, never open/append/fsync/compaction or native callback.
    writers:Mutex<BTreeMap<RegionCoord,RegionWalWriter>>,
    stats:Arc<Mutex<BTreeMap<RegionCoord,RegionWalStats>>>,
    failed:BTreeSet<RegionCoord>,plans:BTreeMap<RegionCoord,RegionCompactionTicket>,
}
impl WalActor{
    fn take_writer(&mut self,region:RegionCoord)->R<RegionWalWriter>{
        if self.failed.contains(&region){return Err(RuntimeBridgeError::Wal("region quarantined; native recovery required".into()));}
        self.authority.verify_epoch(self.world_epoch)?;
        let existing={self.writers.lock().remove(&region)};if let Some(w)=existing{return Ok(w);}
        let result=match self.authority.region_open_plan(self.world_epoch,region)?{
            RegionOpenPlan::Existing=>RegionWalWriter::open(&self.root,region,self.validation.clone(),self.durability.clone()),
            RegionOpenPlan::CreateFromVerifiedBase(bytes)=>RegionWalWriter::create(&self.root,region,&bytes,self.validation.clone(),self.durability.clone()),
        };
        match result{Ok((w,_report))=>{self.refresh(region,&w,None);Ok(w)},Err(e)=>{
            self.failed.insert(region);self.stats.lock().insert(region,RegionWalStats{generation:0,durable_seq:0,edit_count:0,wal_bytes:0,poisoned:true,compaction_required:false});Err(walerr(e))
        }}
    }
    fn refresh(&self,region:RegionCoord,w:&RegionWalWriter,increment:Option<usize>){
        let previous=self.stats.lock().get(&region).cloned();
        let edit_count=match(increment,previous.as_ref()){(Some(n),Some(old))=>old.edit_count.saturating_add(n),_=>w.overlay().ordered_records.iter().fold(0usize,|a,r|a.saturating_add(edit_weight(&r.op)))};
        let stat=RegionWalStats{generation:w.generation(),durable_seq:w.last_seq(),edit_count,wal_bytes:w.wal_bytes(),poisoned:w.is_poisoned()||self.failed.contains(&region),compaction_required:increment.is_some()&&previous.is_some_and(|s|s.compaction_required)};
        self.stats.lock().insert(region,stat);
    }
    fn put_writer(&self,region:RegionCoord,w:RegionWalWriter){self.writers.lock().insert(region,w);}
    fn append(&mut self,permit:WalMutationPermit,op:WalOp)->R<DurableWalReceipt>{
        if permit.world_epoch!=self.world_epoch||permit.nonce==0||permit.native_revision==0{return Err(RuntimeBridgeError::Stale);}
        let region=permit.region;
        self.authority.verify_epoch(self.world_epoch)?;
        self.authority.claim(permit,&op)?;
        let mut w=self.take_writer(region)?;
        let weight=edit_weight(&op);
        let result=w.append(op);
        // W4 rejects Invalid/Limit before writing. Limit is compaction
        // backpressure, not corruption; preserve writer for compaction.
        let must_compact=matches!(&result,Err(WalError::Limit(_)));
        if w.is_poisoned()||matches!(&result,Err(WalError::Uncertain(_)|WalError::Poisoned|WalError::Corrupt(_)|WalError::Io(_))){self.failed.insert(region);}
        let r=result.map(|seq|DurableWalReceipt{permit,region_generation:w.generation(),seq}).map_err(walerr);
        self.refresh(region,&w,Some(if r.is_ok(){weight}else{0}));
        if must_compact && let Some(s)=self.stats.lock().get_mut(&region){s.compaction_required=true;}
        self.put_writer(region,w);r
    }
    fn flush_all(&mut self)->R<FlushReport>{
        self.authority.verify_epoch(self.world_epoch)?;
        let mut keys:Vec<_>={self.writers.lock().keys().copied().collect()};keys.sort_unstable_by_key(|r|(r.rx,r.rz));
        let mut report=FlushReport::default();let mut failures=Vec::new();
        // Even when one region is quarantined, flush other writers. Do not
        // mark failed regions durable just because another region succeeded.
        for region in keys{
            let old={self.writers.lock().remove(&region)};let Some(mut w)=old else{continue;};
            match w.flush_verified_digest(){
                Ok(cut) if !self.failed.contains(&region)&&!w.is_poisoned()=>{
                    let receipt=RegionFlushReceipt::from_cut(&self.flush_owner,cut);
                    if let Err(e)=self.flush_owner.verify_cut(&receipt,region,w.generation(),w.last_seq()){
                        tracing::error!(?region,?e,"ARW flushed cut identity mismatch");self.failed.insert(region);failures.push((region.rx,region.rz));
                    }else{report.regions.push(receipt);}
                }
                Ok(_)=>{failures.push((region.rx,region.rz));}
                Err(e)=>{tracing::error!(?region,?e,"ARW flushed cut verification failed");self.failed.insert(region);failures.push((region.rx,region.rz));}
            }
            self.refresh(region,&w,Some(0));self.put_writer(region,w);
        }
        if !self.failed.is_empty(){
            for r in &self.failed{if !failures.contains(&(r.rx,r.rz)){failures.push((r.rx,r.rz));}}
        }
        if failures.is_empty(){Ok(report)}else{Err(RuntimeBridgeError::Wal(format!("flush/recovery incomplete for regions {failures:?}")))}
    }
    // Periodic health sync has no external durable receipt; do not re-read
    // multi-GiB immutable base data every idle timer. Explicit flush/stop
    // uses the full verified physical digest above.
    fn flush_health(&mut self)->R<()>{
        let keys:Vec<_>=self.writers.lock().keys().copied().collect();
        for region in keys{
            let old=self.writers.lock().remove(&region);let Some(mut w)=old else{continue;};
            if let Err(e)=w.flush(){tracing::error!(?region,?e,"ARW periodic region health sync failed");self.failed.insert(region);}
            self.refresh(region,&w,Some(0));self.put_writer(region,w);
        }
        if self.failed.is_empty(){Ok(())}else{Err(RuntimeBridgeError::Wal("periodic WAL health sync requires recovery".into()))}
    }
    fn begin(&mut self,r:RegionCoord)->R<RegionCompactionTicket>{
        if self.plans.contains_key(&r){return Err(RuntimeBridgeError::Busy);}
        let w=self.take_writer(r)?;
        let res=w.begin_compaction().map(|plan|RegionCompactionTicket{region:r,plan:Arc::new(plan),base_path:w.active_base_path().to_owned()})
            .ok_or(RuntimeBridgeError::Integration("no compactable durable WAL"));
        self.put_writer(r,w);
        if let Ok(ticket)=&res{self.plans.insert(r,ticket.clone());}res
    }
    fn check_ticket(&self,t:&RegionCompactionTicket)->R<()>{
        let saved=self.plans.get(&t.region).ok_or(RuntimeBridgeError::Stale)?;
        if !Arc::ptr_eq(&saved.plan,&t.plan)||saved.base_path!=t.base_path{return Err(RuntimeBridgeError::Stale);}Ok(())
    }
    fn commit(&mut self,t:RegionCompactionTicket,bytes:Vec<u8>)->R<CompactionAck>{
        self.check_ticket(&t)?;let region=t.region;let mut w=self.take_writer(region)?;
        let r=(||{
            self.authority.verify_epoch(self.world_epoch)?;
            check(w.generation()==t.plan.generation&&w.active_base_path()==t.base_path.as_path()&&w.last_seq()>=t.plan.snapshot_through_seq,"compaction owner/fence")?;
            // Builder worked off-actor on immutable pinned base + plan.
            // W4 commit calls native validate_base_bytes and
            // validate_compaction with its retained exact plan before
            // atomic publication. No duplicate full archive validation here.
            let logical=region_arw_path(&self.root,region);
            w.commit_compaction(&logical,&bytes,t.plan.snapshot_through_seq).map_err(walerr)?;
            Ok(CompactionAck{region,generation:w.generation(),durable_seq:w.last_seq()})
        })();
        if r.is_err()&&!w.is_poisoned()&&w.cancel_compaction(t.plan.snapshot_through_seq).is_err(){self.failed.insert(region);}
        self.plans.remove(&region);
        if w.is_poisoned(){self.failed.insert(region);}
        self.refresh(region,&w,if r.is_ok(){None}else{Some(0)});self.put_writer(region,w);r
    }
    fn abort(&mut self,t:RegionCompactionTicket)->R<()>{
        self.check_ticket(&t)?;let mut w=self.take_writer(t.region)?;
        let r=w.cancel_compaction(t.plan.snapshot_through_seq).map_err(walerr);
        if r.is_ok(){self.plans.remove(&t.region);}else{self.failed.insert(t.region);}
        self.refresh(t.region,&w,Some(0));self.put_writer(t.region,w);r
    }
    fn fence_unobserved(&mut self,region:RegionCoord,operation:&'static str){
        // The receiver may not know whether the mutation was durable. Keep
        // actual on-disk receipts, prohibit additional mutation/compaction,
        // and require native reconciliation. Never report cancellation as
        // if it were rollback of a durable append or generation publication.
        self.failed.insert(region);
        if let Some(stats)=self.stats.lock().get_mut(&region){stats.poisoned=true;}
        tracing::error!(?region,operation,"ARW owner receipt lost; region fenced for reconciliation");
    }
    fn deliver_flush(&mut self,tx:SyncSender<R<FlushReport>>,operation:&'static str){
        if let Err(mpsc::SendError(result))=tx.send(self.flush_all()){
            match result{
                Ok(report)=>tracing::warn!(operation,regions=report.regions.len(),"ARW completed flush but receiver closed"),
                Err(error)=>tracing::error!(operation,?error,"ARW failed flush and receiver closed"),
            }
        }
    }
    fn run(mut self,rx:Receiver<WalCommand>,interval:Duration){
        // W4 append success already fsyncs record and receipt sidecar. Periodic
        // flushing here is a health/barrier check, not a delayed durability ACK.
        loop{match rx.recv_timeout(interval){
            Ok(WalCommand::Append(p,op,_charge,tx))=>{
                if let Err(mpsc::SendError(result))=tx.send(self.append(p,op)){
                    match result{
                        Ok(receipt)=>tracing::warn!(region=?p.region,generation=receipt.region_generation,seq=receipt.seq,"ARW durable append receipt receiver closed"),
                        Err(error)=>tracing::error!(region=?p.region,?error,"ARW rejected/uncertain append receipt receiver closed"),
                    }
                    self.fence_unobserved(p.region,"append");
                }
            }
            Ok(WalCommand::Flush(tx))=>self.deliver_flush(tx,"flush"),
            Ok(WalCommand::Begin(r,tx))=>{
                if let Err(mpsc::SendError(result))=tx.send(self.begin(r)){
                    match result{
                        Ok(ticket)=>{
                            // No caller has the plan ticket. Abort the exact
                            // current plan while its old generation is retained.
                            match self.abort(ticket){
                                Ok(())=>tracing::warn!(region=?r,"ARW abandoned compaction plan cancelled"),
                                Err(error)=>{
                                    tracing::error!(region=?r,?error,"ARW abandoned compaction cancellation failed");
                                    self.fence_unobserved(r,"begin/cancel");
                                }
                            }
                        }
                        Err(error)=>tracing::warn!(region=?r,?error,"ARW begin rejected and receiver closed"),
                    }
                }
            }
            Ok(WalCommand::Commit(t,b,_charge,tx))=>{
                let region=t.region;
                if let Err(mpsc::SendError(result))=tx.send(self.commit(t,b)){
                    match result{
                        Ok(receipt)=>tracing::warn!(?region,generation=receipt.generation,seq=receipt.durable_seq,"ARW durable compaction receipt receiver closed"),
                        Err(error)=>tracing::error!(?region,?error,"ARW compaction outcome receiver closed"),
                    }
                    self.fence_unobserved(region,"commit");
                }
            }
            Ok(WalCommand::Abort(t,tx))=>{
                let region=t.region;
                if let Err(mpsc::SendError(result))=tx.send(self.abort(t)){
                    match result{
                        Ok(())=>tracing::warn!(?region,"ARW compaction cancellation completed but receiver closed"),
                        Err(error)=>{
                            tracing::error!(?region,?error,"ARW failed compaction cancellation with receiver closed");
                            self.fence_unobserved(region,"abort");
                        }
                    }
                }
            }
            Ok(WalCommand::Stop(tx))=>{self.deliver_flush(tx,"stop");break;}
            Err(mpsc::RecvTimeoutError::Timeout)=>{if let Err(e)=self.flush_health(){tracing::warn!(error=?e,"ARW periodic WAL flush failed");}}
            Err(mpsc::RecvTimeoutError::Disconnected)=>{if let Err(e)=self.flush_health(){tracing::warn!(error=?e,"ARW WAL actor closed with recovery pending");}break;}
        }}
    }
}
/// One storage actor owns the writer map (and W4 process lock) for the live
/// world epoch. Reopen/reconcile under native exclusion after poison. No
/// disk mutation on the tick owner and no lock across disk compaction.
/// Dropping a receipt receiver does NOT undo or cancel a durable record.
pub struct ArwWalPersistenceCoordinator{
    world_epoch:u64,flush_owner:RegionFlushOwner,authority:Arc<dyn WalRuntimeAuthority>,sender:Option<SyncSender<WalCommand>>,join:Option<JoinHandle<()>>,
    stats:Arc<Mutex<BTreeMap<RegionCoord,RegionWalStats>>>,edit_threshold:usize,byte_threshold:u64,
    limits:WalQueueLimits,queued_bytes:Arc<AtomicUsize>,
}
impl ArwWalPersistenceCoordinator{
    pub fn new(root:PathBuf,world_epoch:u64,cfg:&WorldStorageConfig,authority:Arc<dyn WalRuntimeAuthority>,
        validation:Arc<dyn WalValidation>,durability:Arc<dyn DirectorySync>)->R<Self>{
        Self::new_with_limits(root,world_epoch,cfg,authority,validation,durability,WalQueueLimits::default())
    }
    pub fn new_with_limits(root:PathBuf,world_epoch:u64,cfg:&WorldStorageConfig,authority:Arc<dyn WalRuntimeAuthority>,
        validation:Arc<dyn WalValidation>,durability:Arc<dyn DirectorySync>,limits:WalQueueLimits)->R<Self>{
        check(limits.command_capacity>0&&limits.queued_bytes>0&&limits.max_compaction_bytes>0&&limits.max_compaction_bytes<=limits.queued_bytes&&limits.max_compaction_bytes<=2*1024*1024*1024usize,"WAL queue limits")?;
        check(world_epoch!=0&&cfg.wal_flush_interval_ms>0&&cfg.compaction_edit_threshold>0&&cfg.compaction_wal_bytes_threshold>0,"WAL coordinator config")?;
        authority.verify_epoch(world_epoch)?;
        let(tx,rx)=mpsc::sync_channel(limits.command_capacity);let stats=Arc::new(Mutex::new(BTreeMap::new()));
        let flush_owner=RegionFlushOwner{epoch:world_epoch,token:Arc::new(())};
        let actor=WalActor{root,world_epoch,flush_owner:flush_owner.clone(),authority:authority.clone(),validation,durability,writers:Mutex::new(BTreeMap::new()),stats:stats.clone(),failed:BTreeSet::new(),plans:BTreeMap::new()};
        let interval=Duration::from_millis(cfg.wal_flush_interval_ms);
        let join=thread::Builder::new().name("arw-wal-owner".into()).spawn(move||actor.run(rx,interval))?;
        Ok(Self{world_epoch,flush_owner,authority,sender:Some(tx),join:Some(join),stats,edit_threshold:cfg.compaction_edit_threshold,byte_threshold:cfg.compaction_wal_bytes_threshold,limits,queued_bytes:Arc::new(AtomicUsize::new(0))})
    }
    fn tx(&self)->R<&SyncSender<WalCommand>>{self.sender.as_ref().ok_or(RuntimeBridgeError::Closed)}
    fn record(&self,region:RegionCoord,op:WalOp,revision:Option<u64>)->R<PendingWalWrite>{
        let charge=QueueCharge::acquire(&self.queued_bytes,op_charge(region,&op)?,self.limits.queued_bytes)?;
        let permit=self.authority.prepare(self.world_epoch,region,&op,revision)?;
        if permit.world_epoch!=self.world_epoch||permit.region!=region||permit.native_revision==0||permit.nonce==0||revision.is_some_and(|n|n!=permit.native_revision){return Err(RuntimeBridgeError::Stale);}
        let(tx,rx)=mpsc::sync_channel(1);
        self.tx()?.try_send(WalCommand::Append(permit,op,charge,tx)).map_err(|e|match e{TrySendError::Full(_)=>RuntimeBridgeError::Busy,TrySendError::Disconnected(_)=>RuntimeBridgeError::Closed})?;
        Ok(PendingWalWrite{permit,rx})
    }
    pub fn record_block_edit(&self,cx:i32,cz:i32,lx:u8,y:i16,lz:u8,block_state:String)->R<PendingWalWrite>{
        local_edit_valid(lx,y,lz)?;check(!block_state.is_empty(),"empty state key")?;
        self.record(RegionCoord::from_chunk(cx,cz),WalOp::SetBlock{cx,cz,lx,y,lz,block_state},None)
    }
    pub fn record_block_batch(&self,cx:i32,cz:i32,palette:Vec<String>,edits:Vec<(u8,i16,u8,u16)>)->R<PendingWalWrite>{
        check(!palette.is_empty()&&palette.len()<=usize::from(u16::MAX)+1&&!edits.is_empty()&&edits.len()<=16*16*384,"WAL palette/batch bounds")?;
        check(palette.iter().all(|s|!s.is_empty()&&s.len()<=4096),"block state key length")?;
        let mut seen=BTreeSet::new();for &(lx,y,lz,idx)in &edits{
            local_edit_valid(lx,y,lz)?;check(usize::from(idx)<palette.len()&&seen.insert((lx,y,lz)),"invalid or duplicate batch cell")?;
        }
        self.record(RegionCoord::from_chunk(cx,cz),WalOp::SetBlockBatch{cx,cz,palette,edits},None)
    }
    /// Bridges an actual changed record from the tick-owned MutableWorldLayer.
    /// Native prepare verifies record/new-state mapping and the revision.
    /// Host must hold outgoing mutation acknowledgement until this receipt
    /// and its own authoritative overlay/publication handshake both resolve.
    pub fn record_native_change(&self,change:&BlockChangeRecord,canonical:String)->R<Option<PendingWalWrite>>{
        if !change.changed(){return Ok(None);}
        check(change.revision!=0&&!canonical.is_empty(),"native mutation revision/state")?;
        let(x,y,z)=change.pos;let cy=i16::try_from(y).map_err(|_|invalid("native block y"))?;
        let(cx,cz,lx,lz)=(x.div_euclid(16),z.div_euclid(16),x.rem_euclid(16) as u8,z.rem_euclid(16) as u8);
        local_edit_valid(lx,cy,lz)?;
        // Actual record section and state ID must match the canonical state
        // key under native authority; adapter sees exact revision.
        check(change.section.x==cx&&change.section.y==y.div_euclid(16)&&change.section.z==cz,"native change section")?;
        self.record(RegionCoord::from_chunk(cx,cz),WalOp::SetBlock{cx,cz,lx,y:cy,lz,block_state:canonical},Some(change.revision)).map(Some)
    }
    pub fn regions_needing_compaction(&self)->Vec<RegionCoord>{
        let mut r:Vec<_>=self.stats.lock().iter().filter(|(_,s)|!s.poisoned&&(s.compaction_required||s.edit_count>=self.edit_threshold||s.wal_bytes>=self.byte_threshold)).map(|(r,_)|*r).collect();
        r.sort_unstable_by_key(|r|(r.rx,r.rz));r
    }
    pub fn region_stats(&self,region:RegionCoord)->Option<RegionWalStats>{self.stats.lock().get(&region).cloned()}
    fn request<T>(&self,make:impl FnOnce(SyncSender<R<T>>)->WalCommand)->R<T>{
        // Off tick owner, FIFO barrier. Sender is bounded; waiting here is
        // explicit and never holds storage state locks.
        let(tx,rx)=mpsc::sync_channel(1);self.tx()?.send(make(tx)).map_err(|_|RuntimeBridgeError::Closed)?;
        rx.recv().map_err(|_|RuntimeBridgeError::Wal("actor response unknown".into()))?
    }
    pub fn flush_owner(&self)->RegionFlushOwner{self.flush_owner.clone()}
    pub fn flush_all(&self)->R<FlushReport>{self.request(WalCommand::Flush)}
    pub fn begin_compaction(&self,r:RegionCoord)->R<RegionCompactionTicket>{self.request(|tx|WalCommand::Begin(r,tx))}
    pub fn commit_compaction(&self,t:RegionCompactionTicket,new_arw_bytes:Vec<u8>)->R<CompactionAck>{
        check(!new_arw_bytes.is_empty()&&new_arw_bytes.len()<=self.limits.max_compaction_bytes,"compaction candidate admission")?;
        let charge=QueueCharge::acquire(&self.queued_bytes,new_arw_bytes.capacity(),self.limits.queued_bytes)?;
        self.request(|tx|WalCommand::Commit(t,new_arw_bytes,charge,tx))
    }
    pub fn abort_compaction(&self,t:RegionCompactionTicket)->R<()>{self.request(|tx|WalCommand::Abort(t,tx))}
    /// Graceful shutdown: runtime first stops new mutation admission, drains
    /// native application receipts, then invokes this off tick owner. If
    /// any WAL is poisoned, return failure and preserve recovery data.
    pub fn shutdown(mut self)->R<FlushReport>{
        let result=self.request(WalCommand::Stop);self.sender.take();
        if let Some(j)=self.join.take() && j.join().is_err(){return Err(RuntimeBridgeError::Wal("WAL actor panic/unknown outcome".into()));}
        result
    }
}
impl Drop for ArwWalPersistenceCoordinator{
    fn drop(&mut self){
        // Best effort only; explicit shutdown reports failure. Actor drains
        // accepted queued messages on disconnect, then attempts flush.
        self.sender.take();if let Some(j)=self.join.take() && j.join().is_err(){tracing::warn!("ARW WAL actor join failed on drop");}
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use glam::{DVec3,Vec3,Quat};
    use super::super::display_scene::SceneDisplayKind;
    use super::super::migrate::StorageProfile;
    fn prop(x:f64,z:f64,view:f32)->DisplaySceneEntity{
        DisplaySceneEntity{uuid:None,kind:SceneDisplayKind::Block{block_state:"minecraft:stone".into(),properties:vec![]},
            pos:DVec3::new(x,64.,z),yaw:0.,pitch:0.,translation:Vec3::ZERO,left_rotation:Quat::IDENTITY,right_rotation:Quat::IDENTITY,
            scale:Vec3::ONE,view_range:view,width:1.,height:1.,shadow_radius:0.,shadow_strength:1.,glow_color_override:None,brightness:None,
            billboard:0,interpolation_duration:0,teleport_duration:0,tags:vec![],passengers:vec![],extra_nbt:vec![]}
    }
    fn idx(v:Vec<DisplaySceneEntity>)->DisplaySpatialIndex{DisplaySpatialIndex::from_scene(DisplayScene::from_entities(v),7).unwrap()}
    fn publish(t:&mut PlayerDisplayTracker,n:usize)->Vec<DisplayHandleId>{
        let tickets=t.drain_spawn_tickets(n).unwrap();let ids=tickets.iter().map(|t|t.id).collect();
        for p in tickets{t.complete(DisplayReceipt::Published(p)).unwrap();}ids
    }
    #[test]fn normal_incremental_across_border(){
        let i=idx(vec![prop(-1.,0.,1.),prop(0.,0.,1.),prop(16.,0.,1.),prop(32.,0.,1.)]);
        let mut t=PlayerDisplayTracker::new(11,7).unwrap();let d=t.try_update_player_view(&i,0.,0.,1).unwrap();
        assert_eq!(d.to_spawn.len(),3);assert_eq!(publish(&mut t,99).len(),3);
        let d=t.try_update_player_view(&i,16.,0.,1).unwrap();
        assert_eq!(d.to_spawn.len(),1);assert_eq!(i.entity(d.to_spawn[0]).unwrap().pos.x,32.);
        assert_eq!(d.to_despawn.len(),1);assert_eq!(i.entity(d.to_despawn[0]).unwrap().pos.x,-1.);
        assert_eq!(t.try_update_player_view(&i,17.,1.,1).unwrap(),DisplayViewDelta::default());
        assert_eq!(publish(&mut t,99).len(),1);let p=t.drain_despawn_tickets(1).unwrap()[0];
        t.complete(DisplayReceipt::Published(p)).unwrap();assert!(!t.published(p.id));
    }
    #[test]fn rect_difference_visits_only_changed_strip(){
        let a=Rect::at(0,0,3);let b=Rect::at(1,0,3);let mut left=Vec::new();let mut right=Vec::new();
        a.minus(Some(b),|c|left.push(c));b.minus(Some(a),|c|right.push(c));
        assert_eq!(left.len(),7);assert_eq!(right.len(),7);assert!(left.iter().all(|x|x.0==-3));assert!(right.iter().all(|x|x.0==4));
    }
    #[test]fn macro_view_range8_remains_at_six_chunks(){
        let i=idx(vec![prop(0.,0.,8.)]);assert_eq!(i.macro_entries().len(),1);
        let mut t=PlayerDisplayTracker::new(1,7).unwrap();let d=t.try_update_player_view(&i,0.,0.,3).unwrap();
        assert_eq!(d.to_spawn.len(),1);let id=publish(&mut t,1)[0];
        let d=t.try_update_player_view(&i,96.,0.,3).unwrap();assert_eq!(d,DisplayViewDelta::default());assert!(t.published(id));
        let d=t.try_update_player_view(&i,1000.,0.,3).unwrap();assert_eq!(d.to_despawn,vec![id]);
    }
    #[test]fn macro_query_large_finite_radius_and_base_view(){
        let m=MacroIndex::build(vec![MacroDisplayBound{id:1,anchor_x:0.,anchor_z:0.,effective_radius_blocks:f64::from(f32::MAX)},
            MacroDisplayBound{id:2,anchor_x:100.,anchor_z:0.,effective_radius_blocks:1.}]);
        assert_eq!(m.query(1e10,0.,16.),BTreeSet::from([1]));assert_eq!(m.query(90.,0.,16.),BTreeSet::from([1,2]));
    }
    #[test]fn macro_index_matches_exact_scan_bounded_fixture(){
        let entries:Vec<_>=(0..128).map(|n|MacroDisplayBound{id:n,anchor_x:f64::from(n)*23.,anchor_z:f64::from(n%7)*19.,effective_radius_blocks:33.+f64::from(n%11)*15.}).collect();
        let index=MacroIndex::build(entries.clone());
        for x in [0.,32.,123.,513.,1000.,3000.]{
            let brute=entries.iter().filter(|m|(x-m.anchor_x).hypot(9.-m.anchor_z)<=64f64.max(m.effective_radius_blocks)).map(|m|m.id).collect::<BTreeSet<_>>();
            assert_eq!(index.query(x,9.,64.),brute);
        }
    }
    #[test]fn paced_spawn_and_no_duplicates(){
        let i=idx((0..500).map(|_|prop(1.,1.,1.)).collect());let mut t=PlayerDisplayTracker::new(1,7).unwrap();
        assert_eq!(t.update_player_view(&i,1.,1.,0).to_spawn.len(),500);
        let mut seen=BTreeSet::new();for _ in 0..5{let ids=t.drain_spawn_batch(100);assert_eq!(ids.len(),100);
            for id in ids{assert!(!t.published(id));assert!(seen.insert(id));let p=t.pending_ticket(id).unwrap();t.complete(DisplayReceipt::Published(p)).unwrap();}}
        assert_eq!(seen.len(),500);assert!(t.drain_spawn_batch(1).is_empty());
    }
    #[test]fn in_flight_backpressure_and_rejected_requeue(){
        let i=idx((0..(MAX_IN_FLIGHT_DISPLAY_OPS+3)).map(|_|prop(0.,0.,1.)).collect());let mut t=PlayerDisplayTracker::new(1,7).unwrap();
        t.try_update_player_view(&i,0.,0.,0).unwrap();let first=t.drain_spawn_tickets(usize::MAX).unwrap();
        assert_eq!(first.len(),MAX_IN_FLIGHT_DISPLAY_OPS);assert!(t.drain_spawn_batch(100).is_empty());
        let p=first[0];let d=t.complete(DisplayReceipt::Rejected(p)).unwrap();assert_eq!(d.to_spawn,vec![p.id]);assert!(!t.published(p.id));
        let q=t.drain_spawn_tickets(1).unwrap()[0];assert_eq!(q.id,p.id);assert_ne!(q.sequence,p.sequence);
    }
    #[test]fn stale_ack_and_crossing_during_spawn(){
        let i=idx(vec![prop(0.,0.,1.)]);let mut t=PlayerDisplayTracker::new(12,7).unwrap();
        t.try_update_player_view(&i,0.,0.,0).unwrap();let p=t.drain_spawn_tickets(1).unwrap()[0];
        assert!(t.complete(DisplayReceipt::Published(DisplayTicket{viewer_generation:13,..p})).is_err());assert!(!t.published(p.id));
        t.try_update_player_view(&i,16.,0.,0).unwrap();assert!(!t.ticket_still_needed(p));
        // It was already admitted before the move; balance its eventual ACK.
        let d=t.complete(DisplayReceipt::Published(p)).unwrap();assert_eq!(d.to_despawn,vec![p.id]);
        let q=t.drain_despawn_tickets(1).unwrap()[0];t.complete(DisplayReceipt::Published(q)).unwrap();assert!(!t.published(p.id));
    }
    #[test]fn reenter_during_despawn_balances_spawn(){
        let i=idx(vec![prop(0.,0.,1.)]);let mut t=PlayerDisplayTracker::new(1,7).unwrap();
        t.try_update_player_view(&i,0.,0.,0).unwrap();let id=publish(&mut t,1)[0];
        t.try_update_player_view(&i,16.,0.,0).unwrap();let p=t.drain_despawn_tickets(1).unwrap()[0];
        t.try_update_player_view(&i,0.,0.,0).unwrap();assert!(!t.ticket_still_needed(p));
        assert_eq!(t.complete(DisplayReceipt::Published(p)).unwrap().to_spawn,vec![id]);assert!(!t.published(id));
    }
    #[test]fn invalid_live_scene_and_faulted_view(){
        assert!(DisplaySpatialIndex::from_scene(DisplayScene::from_entities(vec![prop(f64::NAN,0.,1.)]),7).is_err());
        let i=idx(vec![prop(0.,0.,1.)]);let mut t=PlayerDisplayTracker::new(1,7).unwrap();
        assert_eq!(t.update_player_view(&i,f64::INFINITY,0.,0),DisplayViewDelta::default());assert!(t.faulted());
        assert!(t.drain_spawn_tickets(1).is_err());
    }
    #[test]fn default_config_and_negative_region_routing(){
        let c=WorldStorageConfig::default();assert_eq!(c.mode,WorldStorageMode::AutoArw);
        assert!(matches!(c.migrate.profile,StorageProfile::Archival));assert!(c.migrate.keep_legacy_anvil);
        assert_eq!(RegionCoord::from_chunk(-1,-33),RegionCoord{rx:-1,rz:-2});
        assert!(local_edit_valid(15,-64,15).is_ok());assert!(local_edit_valid(16,0,0).is_err());
    }
    #[test]fn wal_queue_charge_releases_and_batch_payload_is_bounded(){
        let bytes=Arc::new(AtomicUsize::new(0));let guard=QueueCharge::acquire(&bytes,9,10).unwrap();
        assert!(matches!(QueueCharge::acquire(&bytes,2,10),Err(RuntimeBridgeError::Busy)));drop(guard);
        assert_eq!(bytes.load(AtomicOrdering::Acquire),0);
        let r=RegionCoord{rx:0,rz:0};let op=WalOp::SetBlockBatch{cx:0,cz:0,palette:vec!["x".repeat(4096);4096],edits:vec![(0,64,0,0)]};
        assert!(op_charge(r,&op).is_err()); // valid entry lengths, excess aggregate bytes
    }
    #[test]fn region_flush_owner_verify_cut_and_consume_cut_reject_cross_owner_and_mutated_fields(){
        use super::super::container::{ArwArchiveInput,ArwFlags,ZlibCompressor,build_archive};
        use super::super::wal::{ArchiveMutationProfile,ArchiveWalValidator,WalResult};
        use std::sync::atomic::Ordering as AOrd;

        static DIR_SEQ:AtomicU64=AtomicU64::new(0);
        struct CrossTemp(PathBuf);
        impl CrossTemp{
            fn new()->Self{
                loop{
                    let p=std::env::temp_dir().join(format!("arw-rb-cut-{}-{}",std::process::id(),DIR_SEQ.fetch_add(1,AOrd::Relaxed)));
                    match std::fs::create_dir(&p){
                        Ok(())=>return Self(p),
                        Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>continue,
                        Err(e)=>panic!("{e}"),
                    }
                }
            }
        }
        impl Drop for CrossTemp{
            fn drop(&mut self){if let Err(e)=std::fs::remove_dir_all(&self.0){eprintln!("runtime_bridge test cleanup: {e}");}}
        }
        struct TestSync;
        impl DirectorySync for TestSync{
            fn sync_dir(&self,dir:&Path)->WalResult<()>{
                if !std::fs::symlink_metadata(dir)?.is_dir(){return Err(WalError::Invalid("test dir"));}
                Ok(())
            }
        }
        let fingerprint=[0x33u8;32];
        let region=RegionCoord{rx:0,rz:0};
        let base_input=ArwArchiveInput{
            flags:ArwFlags::SHARDED_REGION|ArwFlags::HAS_SOURCE_FINGERPRINT,
            data_version:5023,
            section_min_y:-4,
            section_count:24,
            source_fingerprint:fingerprint,
            chunks:vec![ArwChunkInput{
                cx:0,cz:0,
                block_palette:vec!["minecraft:air".into()],
                block_sections:(0..24).map(|_|ChunkBlockSectionInput::Uniform(0)).collect(),
                biome_palette:vec!["minecraft:plains".into()],
                biome_sections:(0..24).map(|_|ChunkBiomeSectionInput::Uniform(0)).collect(),
                block_entities:vec![],light_payload:None,wire_payload:None,
            }],
            display_scene_bytes:None,
        };
        let base_bytes=build_archive(&base_input,&ZlibCompressor::default()).unwrap().0;
        let validator=Arc::new(ArchiveWalValidator::new(
            Arc::new(ZlibCompressor::default()),
            fingerprint,
            BTreeSet::from(["minecraft:plains".into()]),
            BlockEntityNbtEncoding::NamedFull,
            ArchiveMutationProfile::BlockAndExistingEntityEdits,
        ).unwrap());

        let t_a=CrossTemp::new();
        let t_b=CrossTemp::new();
        let auth_a=Arc::new(EpochWalAuthority::new(t_a.0.clone(),1).unwrap());
        let auth_b=Arc::new(EpochWalAuthority::new(t_b.0.clone(),1).unwrap());
        auth_a.register_verified_base(region,base_bytes.clone()).unwrap();
        auth_b.register_verified_base(region,base_bytes).unwrap();
        let cfg=WorldStorageConfig::default();
        let coord_a=ArwWalPersistenceCoordinator::new(t_a.0.clone(),1,&cfg,auth_a,validator.clone(),Arc::new(TestSync)).unwrap();
        let coord_b=ArwWalPersistenceCoordinator::new(t_b.0.clone(),1,&cfg,auth_b,validator,Arc::new(TestSync)).unwrap();

        let durable=coord_a.record_block_edit(0,0,1,64,1,"minecraft:stone".into()).unwrap().wait().unwrap();
        assert_eq!(durable.seq,1);
        let owner_a=coord_a.flush_owner();
        let owner_b=coord_b.flush_owner();

        let mut report=coord_a.flush_all().unwrap();
        assert_eq!(report.regions.len(),1);
        let receipt=report.regions.pop().unwrap();
        assert!(owner_a.verify_cut(&receipt,region,0,1).is_ok());
        // Cross-owner rejection even with identical epoch=1, region=(0,0), gen=0, seq=1.
        assert!(matches!(owner_b.verify_cut(&receipt,region,0,1),Err(RuntimeBridgeError::Stale)));
        // Min-seq rejection.
        assert!(matches!(owner_a.verify_cut(&receipt,region,0,2),Err(RuntimeBridgeError::Stale)));

        // Mutated public fields MUST all be rejected against private FlushedRegionCut witness.
        let mut mutated=receipt;
        mutated.durable_seq=2;
        assert!(matches!(owner_a.verify_cut(&mutated,region,0,1),Err(RuntimeBridgeError::Stale)));
        mutated.durable_seq=1;
        mutated.generation=1;
        assert!(matches!(owner_a.verify_cut(&mutated,region,1,1),Err(RuntimeBridgeError::Stale)));
        mutated.generation=0;
        mutated.region=RegionCoord{rx:1,rz:0};
        assert!(matches!(owner_a.verify_cut(&mutated,RegionCoord{rx:1,rz:0},0,1),Err(RuntimeBridgeError::Stale)));
        mutated.region=region;
        let orig_hex=mutated.sha256_hex.clone();
        mutated.sha256_hex="0".repeat(64);
        assert!(matches!(owner_a.verify_cut(&mutated,region,0,1),Err(RuntimeBridgeError::Stale)));
        mutated.sha256_hex=orig_hex;
        assert!(owner_a.verify_cut(&mutated,region,0,1).is_ok());

        // Cross-owner consume_cut rejected.
        assert!(matches!(owner_b.consume_cut(mutated,region,0,1),Err(RuntimeBridgeError::Stale)));
        // Exact-seq mismatch in consume_cut rejected.
        let wrong_seq_receipt=coord_a.flush_all().unwrap().regions.pop().unwrap();
        assert!(matches!(owner_a.consume_cut(wrong_seq_receipt,region,0,0),Err(RuntimeBridgeError::Stale)));
        // Valid move-only consume_cut returns real FlushedRegionCut.
        let good_receipt=coord_a.flush_all().unwrap().regions.pop().unwrap();
        let cut=owner_a.consume_cut(good_receipt,region,0,1).unwrap();
        assert_eq!((cut.region(),cut.generation(),cut.durable_seq()),(region,0,1));
        assert_ne!(cut.sha256(),[0;32]);

        assert_eq!(coord_a.shutdown().unwrap().regions.len(),1);
        assert_eq!(coord_b.shutdown().unwrap().regions.len(),0);
    }
    #[test]fn epoch_wal_authority_single_use_and_epoch_fencing(){
        let region=RegionCoord{rx:0,rz:0};
        let auth=EpochWalAuthority::new(std::env::temp_dir(),5).unwrap();
        assert_eq!(auth.active_epoch(),5);
        assert!(matches!(auth.verify_epoch(4),Err(RuntimeBridgeError::Stale)));
        assert!(matches!(auth.region_open_plan(5,region),Err(RuntimeBridgeError::Integration(_))));
        auth.register_verified_base(region,b"verified-base".to_vec()).unwrap();
        assert!(matches!(auth.region_open_plan(5,region),Ok(RegionOpenPlan::CreateFromVerifiedBase(_))));

        let op=WalOp::SetBlock{cx:0,cz:0,lx:1,y:64,lz:1,block_state:"minecraft:stone".into()};
        let bad_op=WalOp::SetBlock{cx:0,cz:0,lx:1,y:64,lz:1,block_state:"minecraft:fake_block".into()};
        assert!(auth.prepare(5,region,&bad_op,None).is_err());

        let permit=auth.prepare(5,region,&op,Some(10)).unwrap();
        // Mismatched op rejected and invalidates the single-use permit.
        let permit2=auth.prepare(5,region,&op,Some(11)).unwrap();
        let other_op=WalOp::SetBlock{cx:0,cz:0,lx:2,y:64,lz:1,block_state:"minecraft:stone".into()};
        assert!(matches!(auth.claim(permit2,&other_op),Err(RuntimeBridgeError::Stale)));
        // Valid claim succeeds once, replay rejected.
        assert!(auth.claim(permit,&op).is_ok());
        assert!(matches!(auth.claim(permit,&op),Err(RuntimeBridgeError::Stale)));
        // Non-monotonic revision hint rejected.
        assert!(matches!(auth.prepare(5,region,&op,Some(11)),Err(RuntimeBridgeError::Stale)));
        // Advancing epoch invalidates pending permits and old epoch.
        let permit3=auth.prepare(5,region,&op,Some(12)).unwrap();
        assert_eq!(auth.advance_epoch().unwrap(),6);
        assert!(matches!(auth.verify_epoch(5),Err(RuntimeBridgeError::Stale)));
        assert!(matches!(auth.claim(permit3,&op),Err(RuntimeBridgeError::Stale)));
    }
    #[cfg(unix)]
    mod disk_fixture{
        use super::*;
        use std::sync::atomic::{AtomicU64,Ordering};
        use super::super::super::wal::{RegionWalOverlay,StdDirectorySync,WalResult};
        static NEXT:AtomicU64=AtomicU64::new(0);
        struct Temp(PathBuf);
        impl Temp{fn new()->Self{loop{
            let p=std::env::temp_dir().join(format!("arw-runtime-fixture-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
            match std::fs::create_dir(&p){Ok(())=>return Self(p),Err(e)if e.kind()==std::io::ErrorKind::AlreadyExists=>continue,Err(e)=>panic!("{e}")}
        }}}
        impl Drop for Temp{fn drop(&mut self){if let Err(e)=std::fs::remove_dir_all(&self.0){eprintln!("disk_fixture cleanup: {e}");}}}
        // Test-only synthetic base bytes + permits. Not a production ARW
        // validator, real map, native plugin, or power-loss experiment.
        #[derive(Default)]
        struct FixtureAuthority{nonce:AtomicU64,issued:Mutex<BTreeMap<u64,(RegionCoord,WalOp)>>}
        impl WalRuntimeAuthority for FixtureAuthority{
            fn prepare(&self,e:u64,r:RegionCoord,op:&WalOp,h:Option<u64>)->R<WalMutationPermit>{
                self.verify_epoch(e)?;let nonce=self.nonce.fetch_add(1,Ordering::Relaxed)+1;
                self.issued.lock().insert(nonce,(r,op.clone()));Ok(WalMutationPermit{world_epoch:e,region:r,native_revision:h.unwrap_or(nonce),nonce})
            }
            fn claim(&self,p:WalMutationPermit,op:&WalOp)->R<()>{
                self.verify_epoch(p.world_epoch)?;if self.issued.lock().remove(&p.nonce)==Some((p.region,op.clone())){Ok(())}else{Err(RuntimeBridgeError::Stale)}
            }
            fn verify_epoch(&self,e:u64)->R<()>{if e==1{Ok(())}else{Err(RuntimeBridgeError::Stale)}}
            fn region_open_plan(&self,e:u64,_:RegionCoord)->R<RegionOpenPlan>{self.verify_epoch(e)?;Ok(RegionOpenPlan::CreateFromVerifiedBase(b"synthetic-base".to_vec()))}
        }
        struct FixtureValidation;
        impl WalValidation for FixtureValidation{
            fn validate_base_bytes(&self,_:RegionCoord,b:&[u8])->WalResult<()>{if b.is_empty(){Err(WalError::Invalid("empty fixture base"))}else{Ok(())}}
            fn validate_base_file(&self,_:RegionCoord,p:&Path)->WalResult<()>{if p.metadata()?.len()==0{Err(WalError::Invalid("empty fixture file"))}else{Ok(())}}
            fn validate_op(&self,r:RegionCoord,_:&Path,_:&RegionWalOverlay,op:&WalOp)->WalResult<()>{op.validate(r)}
            fn validate_compaction(&self,_:RegionCoord,_:&Path,p:&CompactionPlan,b:&[u8])->WalResult<()>{
                if b==&p.snapshot_through_seq.to_le_bytes()[..]{Ok(())}else{Err(WalError::Invalid("fixture compaction bytes"))}
            }
        }
        fn coordinator(t:&Temp)->ArwWalPersistenceCoordinator{
            let cfg=WorldStorageConfig{compaction_edit_threshold:2,..WorldStorageConfig::default()};
            ArwWalPersistenceCoordinator::new(t.0.clone(),1,&cfg,Arc::new(FixtureAuthority::default()),Arc::new(FixtureValidation),Arc::new(StdDirectorySync)).unwrap()
        }
        #[test]fn multiple_region_receipts_threshold_and_shutdown(){
            let t=Temp::new();let c=coordinator(&t);
            let a=c.record_block_edit(0,0,1,64,2,"minecraft:stone".into()).unwrap().wait().unwrap();
            let b=c.record_block_edit(-1,-33,1,64,2,"minecraft:stone".into()).unwrap().wait().unwrap();
            assert_eq!(a.seq,1);assert_eq!(b.seq,1);assert_eq!(b.permit.region,RegionCoord{rx:-1,rz:-2});
            let q=c.record_block_batch(0,0,vec!["minecraft:air".into()],vec![(2,64,2,0),(3,64,2,0)]).unwrap().wait().unwrap();
            assert_eq!(q.seq,2);assert_eq!(c.regions_needing_compaction(),vec![a.permit.region]);
            assert_eq!(c.flush_all().unwrap().regions.len(),2);assert_eq!(c.shutdown().unwrap().regions.len(),2);
        }
        #[test]fn compaction_preserves_concurrent_tail_and_abort_releases_plan(){
            let t=Temp::new();let c=coordinator(&t);let r=RegionCoord{rx:0,rz:0};
            for x in [0,1]{c.record_block_edit(0,0,x,64,0,"minecraft:stone".into()).unwrap().wait().unwrap();}
            let a=c.begin_compaction(r).unwrap();c.abort_compaction(a).unwrap();
            let a=c.begin_compaction(r).unwrap();assert_eq!(a.plan().snapshot_through_seq,2);
            c.record_block_edit(0,0,2,64,0,"minecraft:air".into()).unwrap().wait().unwrap();
            let bytes=a.plan().snapshot_through_seq.to_le_bytes().to_vec();let done=c.commit_compaction(a,bytes).unwrap();
            assert_eq!(done.durable_seq,3);assert_eq!(c.region_stats(r).unwrap().edit_count,1);assert_eq!(c.shutdown().unwrap().regions.len(),1);
        }
    }
}
