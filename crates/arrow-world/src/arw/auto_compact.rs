#![forbid(unsafe_code)]
//! ARW background compaction coordinator. No filesystem operations here.
//! Pure policy and receipt verification helpers; actual compaction lives in wal::RegionWalWriter.
//! Read generations pinned immutably; no Tier1 read locks or old-file unlink.
//! Prior WAL/container candidates are not assumed adopted or compiled.
use sha2::{Digest as ShaDigest,Sha256};
use std::sync::Arc;
pub type Digest=[u8;32];
#[derive(Clone,Debug,PartialEq,Eq)]
pub enum CompactError{Invalid(&'static str),Budget,Stale,Unsupported,DurabilityMissing(DurabilityRequirement),Checksum,Unknown,Quarantine}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum DurabilityRequirement{ProviderReceipt,AtomicManifestCas,DataAndDirectorySync,ExclusiveWriterSeal,ImmutableReaderPins}
pub type CompactResult<T>=Result<T,CompactError>;
fn need(b:bool,m:&'static str)->CompactResult<()>{if b{Ok(())}else{Err(CompactError::Invalid(m))}}
fn nz(x:Digest)->bool{x!=[0;32]}
fn label(s:&str)->bool{!s.is_empty()&&s.len()<=4096&&!s.chars().any(char::is_control)}
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct RegionKey{pub dimension:String,pub rx:i32,pub rz:i32,pub root_identity:Digest}
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct Origin{
    pub producer:String,pub version:String,pub data_version:Option<i32>,
    pub source_manifest:Digest,pub raw_originals_manifest:Digest,pub canonical_schema:Digest,
}
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct Artifact{pub native_id:String,pub generation:u64,pub len:u64,pub sha256:Digest}
fn artifact(a:&Artifact,g:u64,max:u64)->CompactResult<()>{
    need(a.generation==g&&label(&a.native_id)&&a.len>0&&a.len<=max&&nz(a.sha256),"invalid artifact")
}
// Ack digest covers exact WAL prefix [0,end), including native header.
// Native validates durable ACK journal (seq/end/digest) separately.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct AckFence{pub lineage:Digest,pub seq:u64,pub end:u64,pub prefix_sha256:Digest}
impl AckFence{
    fn valid(&self,lineage:Digest,header:u64)->bool{
        self.lineage==lineage&&nz(lineage)&&self.end>=header&&nz(self.prefix_sha256)
    }
    fn extends(&self,prefix:&Self)->bool{
        self.lineage==prefix.lineage&&if self.seq==prefix.seq{self==prefix}
            else{self.seq>prefix.seq&&self.end>prefix.end}
    }
}
// Immutable manifest. initial_ack is the durable cutover prefix at creation;
// subsequent appends advance the active ACK journal, not this manifest.
// New WAL header binds exact generation, base digest and base-through seq.
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct GenerationManifest{
    pub region:RegionKey,pub origin:Origin,pub generation:u64,pub manifest_sha256:Digest,
    pub parent_manifest:Option<Digest>,pub base:Artifact,pub base_through:u64,
    pub wal_lineage:Digest,pub wal_header_bytes:u64,pub initial_ack:AckFence,
}
impl GenerationManifest{
    fn validate(&self)->CompactResult<()>{
        need(label(&self.region.dimension)&&nz(self.region.root_identity)&&label(&self.origin.producer)&&label(&self.origin.version)
            &&nz(self.origin.source_manifest)&&nz(self.origin.raw_originals_manifest)&&nz(self.origin.canonical_schema)
            &&self.generation>0&&nz(self.manifest_sha256),"invalid origin/manifest")?;
        if let Some(p)=self.parent_manifest{need(nz(p)&&p!=self.manifest_sha256,"invalid parent lineage")?}
        artifact(&self.base,self.generation,u64::MAX)?;
        need((1..=4096).contains(&self.wal_header_bytes)&&self.initial_ack.valid(self.wal_lineage,self.wal_header_bytes)
            &&self.initial_ack.seq>=self.base_through,"invalid WAL lineage")?;
        if self.initial_ack.seq==self.base_through{need(self.initial_ack.end==self.wal_header_bytes,"empty WAL extent")?}
        else{need(self.initial_ack.end>self.wal_header_bytes,"nonempty WAL extent")?}Ok(())
    }
}
// Reader path gets an actual native immutable generation lease. Arc pins
// retain the exact base/WAL view while publication switches current pointer.
// Native atomic pointer publication required; no RwLock in Tier1 read path.
// H is the native pinned file/mapping handle, not a path to a mutable alias.
pub struct ReadGenerationPin<H>{manifest:Arc<GenerationManifest>,handle:Arc<H>,read_ack:AckFence}
impl<H> ReadGenerationPin<H>{
    pub fn checked(manifest:Arc<GenerationManifest>,handle:Arc<H>,verified_gen:u64,verified_manifest:Digest,read_ack:AckFence)->CompactResult<Self>{
        manifest.validate()?;need(manifest.generation==verified_gen&&manifest.manifest_sha256==verified_manifest
            &&read_ack.valid(manifest.wal_lineage,manifest.wal_header_bytes)&&read_ack.extends(&manifest.initial_ack),"wrong reader pin")?;
        Ok(Self{manifest,handle,read_ack})
    }
    pub fn manifest(&self)->&GenerationManifest{&self.manifest}
    pub fn handle(&self)->&H{&self.handle}
    pub fn acknowledged_prefix(&self)->AckFence{self.read_ack}
}
impl<H> Clone for ReadGenerationPin<H>{fn clone(&self)->Self{Self{manifest:self.manifest.clone(),handle:self.handle.clone(),read_ack:self.read_ack}}}
#[derive(Clone,Debug)]
pub struct AutoCompactPolicy{
    pub wal_threshold_bytes:u64,pub entry_threshold:u64,pub fragmentation_permille:u16,
    pub idle_window_ms:u64,pub cooldown_ms:u64,pub hard_wal_bytes:u64,pub max_base_bytes:u64,
    pub max_tail_bytes:u64,pub max_tail_records:u64,pub max_stage_bytes:u64,
}
impl Default for AutoCompactPolicy{
    fn default()->Self{Self{wal_threshold_bytes:32*1024*1024,entry_threshold:4096,fragmentation_permille:300,
        idle_window_ms:500,cooldown_ms:10_000,hard_wal_bytes:128*1024*1024,max_base_bytes:512*1024*1024,
        max_tail_bytes:16*1024*1024,max_tail_records:4096,max_stage_bytes:640*1024*1024}}
}
impl AutoCompactPolicy{
    fn validate(&self)->CompactResult<()>{
        need(self.wal_threshold_bytes>0&&self.wal_threshold_bytes<=self.hard_wal_bytes&&self.entry_threshold>0
            &&(1..=1000).contains(&self.fragmentation_permille)&&self.max_base_bytes>0&&self.max_tail_bytes>0
            &&self.max_tail_bytes<=self.hard_wal_bytes&&self.max_tail_records>0
            &&self.max_base_bytes.checked_add(self.max_tail_bytes).is_some_and(|n|n<=self.max_stage_bytes),"bad policy")
    }
    pub fn decide(&self,s:&RegionStats,now:u64,last:Option<u64>)->CompactResult<Decision>{
        self.validate()?;s.validate()?;
        let idle=now.checked_sub(s.last_busy_ms).ok_or(CompactError::Stale)?;
        let since=last.map(|v|now.checked_sub(v).ok_or(CompactError::Stale)).transpose()?;
        let hard=s.wal_physical_bytes>=self.hard_wal_bytes;
        let entries=s.ack.seq-s.manifest.base_through;
        let fragmented=s.allocated_bytes>0&&u128::from(s.obsolete_bytes)*1000>=u128::from(s.allocated_bytes)*u128::from(self.fragmentation_permille);
        if !hard&&s.ack.end-s.manifest.wal_header_bytes<self.wal_threshold_bytes&&entries<self.entry_threshold&&!fragmented{return Ok(Decision::NotNeeded)}
        if idle<self.idle_window_ms{return Ok(if hard{Decision::Backpressure}else{Decision::DeferBusy})}
        if since.is_some_and(|n|n<self.cooldown_ms){return Ok(if hard{Decision::Backpressure}else{Decision::DeferCooldown})}
        Ok(Decision::Eligible)
    }
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]pub enum Decision{NotNeeded,DeferBusy,DeferCooldown,Eligible,Backpressure}
#[derive(Clone,Debug)]
pub struct RegionStats{pub manifest:GenerationManifest,pub ack:AckFence,pub wal_physical_bytes:u64,
    pub allocated_bytes:u64,pub obsolete_bytes:u64,pub last_busy_ms:u64}
impl RegionStats{
    fn validate(&self)->CompactResult<()>{
        self.manifest.validate()?;need(self.ack.valid(self.manifest.wal_lineage,self.manifest.wal_header_bytes)
            &&self.ack.extends(&self.manifest.initial_ack)&&self.ack.seq>=self.manifest.base_through
            &&self.wal_physical_bytes>=self.ack.end&&self.obsolete_bytes<=self.allocated_bytes,"invalid active state")
    }
}
// Policy thresholds are local pacing, not benchmark data. Hard cap means
// backpressure/explicit maintenance, never evict acknowledged WAL records.
// Use inside background/native verified reader. SHA over exact encoded
// ordered records including CRC/framing; native actual codec MUST check CRC,
// decoded scope and ACK-ended extent first. Do not assume prior WAL layout.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct RecordDigest{pub after:u64,pub through:u64,pub count:u64,pub bytes:u64,pub sha256:Digest}
pub fn hash_verified_records<'a>(after:u64,through:u64,records:impl IntoIterator<Item=(u64,&'a [u8])>,
    max_bytes:u64,max_records:u64)->CompactResult<RecordDigest>{
    let count=through.checked_sub(after).ok_or(CompactError::Stale)?;if count>max_records{return Err(CompactError::Budget)}
    let mut sha=Sha256::new();sha.update(b"ARW:exact-WAL-records:v1\0");sha.update(after.to_le_bytes());sha.update(through.to_le_bytes());
    let mut last=after;let mut bytes=0u64;
    for (seq,record) in records{
        need(seq==last.checked_add(1).ok_or(CompactError::Budget)?&&seq<=through&&!record.is_empty(),"WAL sequence gap/replay")?;
        bytes=bytes.checked_add(record.len() as u64).ok_or(CompactError::Budget)?;
        if bytes>max_bytes{return Err(CompactError::Budget)}
        sha.update(seq.to_le_bytes());sha.update((record.len() as u64).to_le_bytes());sha.update(record);last=seq;
    }
    need(last==through,"incomplete WAL suffix")?;
    Ok(RecordDigest{after,through,count,bytes,sha256:sha.finalize().into()})
}
// Native worker independently streams exact immutable artifact bytes to
// verify SHA/length before reporting durable fsync receipt. Fragmentation
// of I/O chunks does not affect digest. This helper performs no actual IO.
pub fn verify_exact_bytes<'a>(len:u64,sha:Digest,chunks:impl IntoIterator<Item=&'a [u8]>,limit:u64)->CompactResult<()>{
    need(len<=limit&&nz(sha),"unverified byte extent")?;let mut n=0u64;let mut h=Sha256::new();
    for b in chunks{n=n.checked_add(b.len() as u64).ok_or(CompactError::Budget)?;
        if n>len||n>limit{return Err(CompactError::Budget)}h.update(b);}
    let digest:Digest=h.finalize().into();if n==len&&digest==sha{Ok(())}else{Err(CompactError::Checksum)}
}
pub fn verify_artifact_bytes<'a>(a:&Artifact,chunks:impl IntoIterator<Item=&'a [u8]>,limit:u64)->CompactResult<()>{
    artifact(a,a.generation,limit)?;verify_exact_bytes(a.len,a.sha256,chunks,limit)
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]pub enum TailState{None,ProvenUnacknowledgedSuffix,Ambiguous}
#[derive(Clone,Debug)]
pub struct RecoveryEvidence{
    pub active:GenerationManifest,pub durable_ack:AckFence,pub verified_initial_ack:AckFence,
    pub verified_base_sha:Digest,pub verified_wal_prefix_sha:Digest,pub records:RecordDigest,pub unack_tail:TailState,
    pub manifest_receipt:Digest,pub ack_journal_receipt:Digest,pub lineage_receipt:Digest,pub raw_retention_receipt:Digest,
}
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct ReplayPlan{pub generation:u64,pub manifest:Digest,pub lineage:Digest,pub after:u64,pub through:u64,pub ack:AckFence}
pub fn recovery_replay(e:&RecoveryEvidence)->CompactResult<ReplayPlan>{
    let m=&e.active;m.validate()?;let ack=e.durable_ack;let r=e.records;
    need(e.verified_initial_ack==m.initial_ack&&ack.valid(m.wal_lineage,m.wal_header_bytes)&&ack.extends(&m.initial_ack)
        &&e.verified_base_sha==m.base.sha256&&e.verified_wal_prefix_sha==ack.prefix_sha256
        &&nz(e.manifest_receipt)&&nz(e.ack_journal_receipt)&&nz(e.lineage_receipt)&&nz(e.raw_retention_receipt),"recovery checksum/lineage")?;
    if e.unack_tail==TailState::Ambiguous{return Err(CompactError::Quarantine)}
    need(r.after==m.base_through&&r.through==ack.seq&&r.count==ack.seq-m.base_through
        &&r.bytes==ack.end-m.wal_header_bytes&&nz(r.sha256),"recovery sequence/extent")?;
    // Replay only verified acknowledged records (after,through] of THIS
    // active lineage. Native may quarantine/truncate only provably
    // unacknowledged final suffix; never repair/truncate mid-file ambiguity.
    Ok(ReplayPlan{generation:m.generation,manifest:m.manifest_sha256,lineage:m.wal_lineage,
        after:m.base_through,through:ack.seq,ack})
}
// No GC/old-generation unlink operation. Native retains source/raw/old base
// even when readers release pins; any eventual reclamation separate approval.
// Stage charge is conservative reservation, NOT measured physical bytes.
// Full footprint (raw copies + old generation) != codec-only size.

#[cfg(test)]
mod tests{
    use super::*;
    fn ack(seq:u64,end:u64,lin:u8,hash:u8)->AckFence{AckFence{lineage:[lin;32],seq,end,prefix_sha256:[hash;32]}}
    fn manifest()->GenerationManifest{GenerationManifest{
        region:RegionKey{dimension:"d".into(),rx:-1,rz:2,root_identity:[1;32]},
        origin:Origin{producer:"fixture".into(),version:"1".into(),data_version:None,source_manifest:[2;32],raw_originals_manifest:[3;32],canonical_schema:[4;32]},
        generation:1,manifest_sha256:[5;32],parent_manifest:None,base:Artifact{native_id:"base.1".into(),generation:1,len:10,sha256:[6;32]},
        base_through:0,wal_lineage:[7;32],wal_header_bytes:20,initial_ack:ack(0,20,7,8)}}
    fn stats()->RegionStats{RegionStats{manifest:manifest(),ack:ack(2,30,7,9),wal_physical_bytes:30,allocated_bytes:100,obsolete_bytes:40,last_busy_ms:0}}
    #[test]fn fragmentation(){assert_eq!(AutoCompactPolicy::default().decide(&stats(),1000,None).unwrap(),Decision::Eligible)}
    #[test]fn busy(){assert_eq!(AutoCompactPolicy::default().decide(&stats(),1,None).unwrap(),Decision::DeferBusy)}
    #[test]fn cooldown(){assert_eq!(AutoCompactPolicy::default().decide(&stats(),1000,Some(900)).unwrap(),Decision::DeferCooldown)}
    #[test]fn hard_cap(){let mut s=stats();let p=AutoCompactPolicy::default();s.wal_physical_bytes=p.hard_wal_bytes;assert_eq!(p.decide(&s,0,None).unwrap(),Decision::Backpressure)}
    #[test]fn hard_cap_idle(){let mut s=stats();let p=AutoCompactPolicy::default();s.wal_physical_bytes=p.hard_wal_bytes;assert_eq!(p.decide(&s,1000,None).unwrap(),Decision::Eligible)}
    #[test]fn invalid_clock(){let mut s=stats();s.last_busy_ms=2;assert!(AutoCompactPolicy::default().decide(&s,1,None).is_err());}
    #[test]fn ack_lineage(){assert!(ack(2,30,7,9).extends(&ack(1,25,7,8)));assert!(!ack(2,30,6,9).extends(&ack(1,25,7,8)));assert!(!ack(2,30,7,1).extends(&ack(2,30,7,2)));}
    #[test]fn sequence_gap(){assert!(hash_verified_records(1,3,[(3,b"x".as_slice())],100,8).is_err());}
    #[test]fn suffix_bytes(){let a=hash_verified_records(1,2,[(2,b"abc".as_slice())],100,8).unwrap();
        let b=hash_verified_records(1,2,[(2,b"abd".as_slice())],100,8).unwrap();assert_ne!(a.sha256,b.sha256);}
    #[test]fn suffix_empty(){let r=hash_verified_records(5,5,std::iter::empty::<(u64,&[u8])>(),0,0).unwrap();assert_eq!(r.count,0);assert_eq!(r.bytes,0);}
    #[test]fn artifact_hash(){let a=Artifact{native_id:"a".into(),generation:2,len:3,sha256:Sha256::digest(b"abc").into()};
        assert!(verify_artifact_bytes(&a,[b"a".as_slice(),b"bc".as_slice()],3).is_ok());assert!(verify_artifact_bytes(&a,[b"abd".as_slice()],3).is_err());}
    #[test]fn recovery_lineage(){
        let m=manifest();let mut e=RecoveryEvidence{active:m.clone(),durable_ack:ack(1,21,7,9),verified_initial_ack:m.initial_ack,
            verified_base_sha:m.base.sha256,verified_wal_prefix_sha:[9;32],records:hash_verified_records(0,1,[(1,b"x".as_slice())],100,8).unwrap(),
            unack_tail:TailState::None,manifest_receipt:[1;32],ack_journal_receipt:[2;32],lineage_receipt:[3;32],raw_retention_receipt:[4;32]};
        assert_eq!(recovery_replay(&e).unwrap().through,1);e.durable_ack.lineage=[8;32];assert!(recovery_replay(&e).is_err());
        e.durable_ack.lineage=[7;32];e.unack_tail=TailState::Ambiguous;assert_eq!(recovery_replay(&e),Err(CompactError::Quarantine));
    }
    #[test]fn old_pin(){let p=ReadGenerationPin::checked(Arc::new(manifest()),Arc::new(()),1,[5;32],ack(0,20,7,8)).unwrap();let held=p.clone();drop(p);assert_eq!(held.manifest().generation,1);}
}
