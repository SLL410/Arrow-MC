#![forbid(unsafe_code)]
//! Read-only audit of an existing saved ARW migration generation.
//! The old unbound pack/benchmark ports had no production source or packer.
//! This implementation reads actual manifest, preserved raw files and ARW
//! codecs. It does NOT pack, mutate a world, assert live snapshot ownership,
//! compare normalized data against a live Anvil oracle, or claim cold load.
use sha2::{Digest as ShaDigest,Sha256};
use std::{collections::BTreeSet,path::Path,time::Instant};
use super::{container::{ArwChunkInput,ChunkBlockSectionInput,ChunkBiomeSectionInput,StreamCompressor},
    display_scene::DisplayScene,migrate::{begin_generation_audit,TopologyKind}};

pub type Digest=[u8;32];
#[derive(Clone,Debug,PartialEq,Eq)]
pub enum BenchError{Invalid(&'static str),Budget,Stale,Mismatch(&'static str),Source(String)}
pub type BenchResult<T>=Result<T,BenchError>;
fn need(b:bool,m:&'static str)->BenchResult<()>{if b{Ok(())}else{Err(BenchError::Invalid(m))}}
fn cap(n:usize,max:usize)->BenchResult<()>{if n<=max{Ok(())}else{Err(BenchError::Budget)}}
fn label(s:&str)->bool{!s.is_empty()&&s.len()<=4096&&!s.chars().any(char::is_control)}
const MAX_BLOB:usize=16*1024*1024;const MAX_RECORDS:usize=65_536;
const MAX_GRID:usize=1_048_576;
#[derive(Clone,Debug)]
pub struct GenerationAuditConfig{
    pub max_chunks:usize,pub max_chunk_canonical_bytes:u64,pub max_world_canonical_bytes:u64,
    pub max_raw_bytes:u64,pub max_member_bytes:u64,pub max_archive_bytes:u64,pub max_total_archive_bytes:u64,
    pub expected_source_fingerprint:Option<Digest>,
}
impl Default for GenerationAuditConfig{
    fn default()->Self{Self{max_chunks:1_000_000,max_chunk_canonical_bytes:64*1024*1024,
        max_world_canonical_bytes:1u64<<40,max_raw_bytes:1u64<<43,max_member_bytes:64u64<<30,
        max_archive_bytes:1u64<<30,max_total_archive_bytes:1u64<<42,expected_source_fingerprint:None}}
}
impl GenerationAuditConfig{
    fn validate(&self)->BenchResult<()>{
        need(self.max_chunks>0&&self.max_chunks<=1_000_000&&self.max_chunk_canonical_bytes>0
            &&self.max_world_canonical_bytes>=self.max_chunk_canonical_bytes&&self.max_member_bytes>0
            &&self.max_raw_bytes>=self.max_member_bytes&&self.max_archive_bytes>0
            &&self.max_total_archive_bytes>=self.max_archive_bytes,"invalid generation audit budget")
    }
}
/// Observed on-disk generation only. No compression ratio against a
/// reconstructed live world or proof of JVM/Anvil semantic equivalence.
#[derive(Clone,Debug)]
pub struct GenerationAuditReport{
    pub generation:String,pub source_generation:String,pub manifest_sha256:Digest,pub source_fingerprint:Digest,
    pub archive_count:usize,pub raw_file_count:usize,pub raw_bytes:u64,pub archive_bytes:u64,
    pub generation_payload_bytes:u64,pub generation_manifest_bytes:u64,pub payload_over_original_ratio:Option<f64>,
    pub chunks:usize,pub sections:usize,pub block_entities:usize,pub display_entities:usize,
    pub normalized_snapshot:CanonicalDigest,pub observed_archive_read_decode_p50_us:Option<f64>,
    pub observed_archive_read_decode_p95_us:Option<f64>,pub observed_archive_read_decode_p99_us:Option<f64>,
    pub raw_bundle_verified_against_manifest:bool,
}

// Canonical framing helpers are independent of storage/backend identity.
pub struct Grid{pub shape:[u16;3],pub palette:Vec<Vec<u8>>,pub indices:Vec<u32>}
pub struct OpaqueRecord{pub key:Vec<u8>,pub bytes:Vec<u8>}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct CanonicalDigest{pub sha256:Digest,pub fnv1a64:u64,pub canonical_bytes:u64}
struct Canon{sha:Sha256,fnv:u64,written:u64,limit:u64}
trait Sink{fn write(&mut self,b:&[u8])->BenchResult<()>;}
impl Canon{
    fn new(limit:u64)->Self{Self{sha:Sha256::new(),fnv:0xcbf29ce484222325,written:0,limit}}
    fn finish(self)->CanonicalDigest{CanonicalDigest{sha256:self.sha.finalize().into(),fnv1a64:self.fnv,canonical_bytes:self.written}}}
impl Sink for Canon{
    fn write(&mut self,b:&[u8])->BenchResult<()>{
        let n=self.written.checked_add(b.len() as u64).ok_or(BenchError::Budget)?;
        if n>self.limit{return Err(BenchError::Budget)}
        self.sha.update(b);for &x in b{self.fnv=(self.fnv^u64::from(x)).wrapping_mul(0x100000001b3)}
        self.written=n;Ok(())
    }
}
struct Dual<'a>{world:&'a mut Canon,chunk:&'a mut Canon}
impl Sink for Dual<'_>{fn write(&mut self,b:&[u8])->BenchResult<()>{self.chunk.write(b)?;self.world.write(b)}}
fn header(s:&mut impl Sink,tag:&[u8],len:u64)->BenchResult<()>{
    s.write(&(tag.len() as u64).to_le_bytes())?;s.write(tag)?;s.write(&len.to_le_bytes())
}
fn field(s:&mut impl Sink,tag:&[u8],b:&[u8])->BenchResult<()>{header(s,tag,b.len() as u64)?;s.write(b)}
fn num(s:&mut impl Sink,tag:&[u8],n:u64)->BenchResult<()>{field(s,tag,&n.to_le_bytes())}
fn int(s:&mut impl Sink,tag:&[u8],n:i32)->BenchResult<()>{field(s,tag,&n.to_le_bytes())}
fn grid(s:&mut impl Sink,tag:&[u8],g:&Grid)->BenchResult<()>{
    field(s,tag,b"grid-v1")?;let mut cells=1usize;
    for x in g.shape{need(x>0,"zero grid axis")?;cells=cells.checked_mul(x as usize).ok_or(BenchError::Budget)?;num(s,b"axis",x as u64)?;}
    cap(cells,MAX_GRID)?;cap(g.palette.len(),MAX_GRID)?;
    need(g.indices.len()==cells&&!g.palette.is_empty(),"grid shape")?;
    let mut palette_bytes=0usize;
    for p in &g.palette{cap(p.len(),MAX_BLOB)?;need(!p.is_empty(),"empty canonical state")?;
        palette_bytes=palette_bytes.checked_add(p.len()).ok_or(BenchError::Budget)?;cap(palette_bytes,64*1024*1024)?;}
    num(s,b"cells",cells as u64)?;
    for &i in &g.indices{let p=g.palette.get(i as usize).ok_or(BenchError::Invalid("palette index"))?;field(s,b"value",p)?;}
    Ok(())
}
fn opaque(s:&mut impl Sink,tag:&[u8],rows:&mut [OpaqueRecord])->BenchResult<()>{
    cap(rows.len(),MAX_RECORDS)?;rows.sort_by(|a,b|a.key.cmp(&b.key));
    need(rows.windows(2).all(|w|w[0].key!=w[1].key),"duplicate opaque key")?;num(s,tag,rows.len() as u64)?;
    for r in rows{cap(r.key.len(),4096)?;need(!r.key.is_empty(),"empty opaque key")?;cap(r.bytes.len(),MAX_BLOB)?;
        field(s,b"opaque-key",&r.key)?;field(s,b"opaque-value",&r.bytes)?;}Ok(())
}
fn elapsed(start:u64,end:u64)->BenchResult<u64>{end.checked_sub(start).ok_or(BenchError::Invalid("nonmonotonic clock"))}
fn percentile(sorted:&[u64],p:usize)->Option<f64>{
    if sorted.is_empty(){return None}
    let rank=(sorted.len()*p).div_ceil(100).max(1);Some(sorted[rank-1]as f64/1000.0)
}
fn nanos(origin:Instant)->BenchResult<u64>{
    u64::try_from(Instant::now().checked_duration_since(origin).ok_or(BenchError::Invalid("nonmonotonic clock"))?.as_nanos()).map_err(|_|BenchError::Budget)
}
fn accumulate(n:&mut usize,value:usize)->BenchResult<()>{*n=n.checked_add(value).ok_or(BenchError::Budget)?;Ok(())}
fn palette_bytes(p:&[String])->BenchResult<Vec<Vec<u8>>>{
    cap(p.len(),MAX_GRID)?;let mut total=0usize;let mut out=Vec::with_capacity(p.len());
    for s in p{total=total.checked_add(s.len()).ok_or(BenchError::Budget)?;cap(total,64*1024*1024)?;out.push(s.as_bytes().to_vec());}Ok(out)
}
fn index_of(i:usize)->BenchResult<u32>{u32::try_from(i).map_err(|_|BenchError::Budget)}
fn chunk_hash(s:&mut impl Sink,c:&mut ArwChunkInput,section_min_y:i16,section_count:u16)->BenchResult<()>{
    field(s,b"domain",b"ARW:saved-chunk:v1")?;int(s,b"chunk-x",c.cx)?;int(s,b"chunk-z",c.cz)?;
    let count=usize::from(section_count);need(c.block_sections.len()==count&&c.biome_sections.len()==count,"decoded section shape")?;
    let mut blocks=Grid{shape:[16,16,16],palette:palette_bytes(&c.block_palette)?,indices:Vec::with_capacity(4096)};
    let mut biomes=Grid{shape:[4,4,4],palette:palette_bytes(&c.biome_palette)?,indices:Vec::with_capacity(64)};
    num(s,b"sections",count as u64)?;
    for (offset,(bs,bm)) in c.block_sections.iter().zip(&c.biome_sections).enumerate(){
        let y=i32::from(section_min_y).checked_add(i32::try_from(offset).map_err(|_|BenchError::Budget)?).ok_or(BenchError::Budget)?;
        int(s,b"section-y",y)?;blocks.indices.clear();biomes.indices.clear();
        match bs{ChunkBlockSectionInput::Uniform(i)=>blocks.indices.resize(4096,index_of(*i)?),
            ChunkBlockSectionInput::Dense(v)=>for &i in v.iter(){blocks.indices.push(index_of(i)?);}}
        match bm{ChunkBiomeSectionInput::Uniform(i)=>biomes.indices.resize(64,index_of(*i)?),
            ChunkBiomeSectionInput::Dense(v)=>for &i in v.iter(){biomes.indices.push(index_of(i)?);}}
        grid(s,b"block-states",&blocks)?;grid(s,b"biomes",&biomes)?;
    }
    cap(c.block_entities.len(),MAX_RECORDS)?;c.block_entities.sort_by_key(|e|(e.x,e.y,e.z));
    need(c.block_entities.windows(2).all(|v|(v[0].x,v[0].y,v[0].z)!=(v[1].x,v[1].y,v[1].z)),"duplicate block entity")?;
    num(s,b"block-entities",c.block_entities.len()as u64)?;
    for e in &c.block_entities{
        let min_y=i32::from(section_min_y).checked_mul(16).ok_or(BenchError::Budget)?;
        let max_y=min_y.checked_add(i32::from(section_count)*16).ok_or(BenchError::Budget)?;
        need(e.x.div_euclid(16)==c.cx&&e.z.div_euclid(16)==c.cz&&e.y>=min_y&&e.y<max_y&&label(&e.id),"block entity outside chunk or profile")?;
        cap(e.nbt_payload.len(),MAX_BLOB)?;
        int(s,b"be-x",e.x)?;int(s,b"be-y",e.y)?;int(s,b"be-z",e.z)?;
        field(s,b"be-type",e.id.as_bytes())?;field(s,b"be-exact-opaque-nbt",&e.nbt_payload)?;
    }
    let mut rows=Vec::new();
    if let Some(b)=c.light_payload.take(){rows.push(OpaqueRecord{key:b"light-cache".to_vec(),bytes:b});}
    if let Some(b)=c.wire_payload.take(){rows.push(OpaqueRecord{key:b"wire-cache".to_vec(),bytes:b});}
    opaque(s,b"stored-optional-cache",&mut rows)?;
    field(s,b"end",b"chunk")
}
/// Actual read-only audit: verify preserved raw files against manifest
/// fingerprints; read, checksum and decode real ARW streams; canonicalize
/// represented terrain/biomes and retain exact NBT/cache/display stream
/// bytes. No native live-world or pack-publication claim is made.
pub fn audit_existing_generation(out:&Path,compressor:&dyn StreamCompressor,c:&GenerationAuditConfig)->BenchResult<GenerationAuditReport>{
    c.validate()?;
    let view=begin_generation_audit(out,c.max_chunks,c.max_raw_bytes,c.max_member_bytes,c.max_archive_bytes,c.max_total_archive_bytes)
        .map_err(|e|BenchError::Source(e.to_string()))?;
    let m=view.manifest();
    if c.expected_source_fingerprint.is_some_and(|h|h!=m.source_fingerprint){return Err(BenchError::Stale);}
    let mut world=Canon::new(c.max_world_canonical_bytes);field(&mut world,b"domain",b"ARW:saved-generation-audit:v1")?;
    field(&mut world,b"source-fingerprint",&m.source_fingerprint)?;int(&mut world,b"data-version",m.data_version)?;
    let topology:&[u8]=match m.topology{TopologyKind::Monolithic=>b"monolithic",TopologyKind::Sharded=>b"sharded"};
    field(&mut world,b"topology",topology)?;num(&mut world,b"archive-count",m.archives.len()as u64)?;
    let mut seen=BTreeSet::new();let mut chunk_count=0usize;let mut sections=0usize;let mut block_entities=0usize;
    let mut display_entities=0usize;let mut archive_bytes=0u64;let mut times=Vec::with_capacity(m.archives.len());
    let clock=Instant::now();
    for (i,record) in m.archives.iter().enumerate(){
        let start=nanos(clock)?;
        let decoded=view.read_archive(i,compressor).map_err(|e|BenchError::Source(e.to_string()))?;
        let mut a=decoded.into_input().map_err(|e|BenchError::Source(e.to_string()))?;
        times.push(elapsed(start,nanos(clock)?)?);
        archive_bytes=archive_bytes.checked_add(record.bytes).ok_or(BenchError::Budget)?;
        field(&mut world,b"archive-path",record.relative_path.as_bytes())?;
        int(&mut world,b"section-min",i32::from(a.section_min_y))?;num(&mut world,b"section-count",u64::from(a.section_count))?;
        a.chunks.sort_by_key(|ch|(ch.cx,ch.cz));num(&mut world,b"archive-chunks",a.chunks.len()as u64)?;
        for ch in &mut a.chunks{
            if !seen.insert((ch.cx,ch.cz)){return Err(BenchError::Mismatch("duplicate decoded chunk"));}
            accumulate(&mut chunk_count,1)?;cap(chunk_count,c.max_chunks)?;
            accumulate(&mut sections,ch.block_sections.len())?;accumulate(&mut block_entities,ch.block_entities.len())?;
            let mut local=Canon::new(c.max_chunk_canonical_bytes);
            chunk_hash(&mut Dual{world:&mut world,chunk:&mut local},ch,a.section_min_y,a.section_count)?;
        }
        if let Some(bytes)=&a.display_scene_bytes{
            let scene=DisplayScene::decode(bytes).map_err(|e|BenchError::Source(e.to_string()))?;
            accumulate(&mut display_entities,scene.total_entity_count())?;
            num(&mut world,b"display-stream-present",1)?;field(&mut world,b"display-stream-exact",bytes)?;
        }else{num(&mut world,b"display-stream-present",0)?;}
    }
    need(chunk_count==m.chunk_count&&sections==m.total_sections&&block_entities==m.block_entity_count
        &&display_entities==m.display_count,"actual decoded generation counts differ from manifest")?;
    let generation_payload_bytes=m.anvil_bytes.checked_add(archive_bytes).ok_or(BenchError::Budget)?;
    need(generation_payload_bytes==m.arw_bytes,"generation payload accounting")?;
    view.verify_unchanged().map_err(|e|BenchError::Source(e.to_string()))?;
    times.sort_unstable();
    Ok(GenerationAuditReport{generation:m.generation.clone(),source_generation:m.source_generation.clone(),manifest_sha256:view.manifest_sha256(),
        source_fingerprint:m.source_fingerprint,archive_count:m.archives.len(),raw_file_count:m.raw_files.len(),
        raw_bytes:m.anvil_bytes,archive_bytes,generation_payload_bytes,generation_manifest_bytes:view.manifest_byte_len(),
        payload_over_original_ratio:(m.anvil_bytes>0).then_some(generation_payload_bytes as f64/m.anvil_bytes as f64),
        chunks:chunk_count,sections,block_entities,display_entities,normalized_snapshot:world.finish(),
        observed_archive_read_decode_p50_us:percentile(&times,50),observed_archive_read_decode_p95_us:percentile(&times,95),
        observed_archive_read_decode_p99_us:percentile(&times,99),raw_bundle_verified_against_manifest:true})
}

#[cfg(test)]
mod tests{
    use super::*;
    fn h(x:&[u8])->Digest{Sha256::digest(x).into()}
    fn g(p:Vec<Vec<u8>>,i:Vec<u32>)->Grid{Grid{shape:[2,1,1],palette:p,indices:i}}
    fn grid_digest(g:&Grid)->CanonicalDigest{let mut s=Canon::new(1024);grid(&mut s,b"blocks",g).unwrap();s.finish()}
    #[test]fn length_framing(){let mut a=Canon::new(1000);let mut b=Canon::new(1000);
        field(&mut a,b"x",b"ab").unwrap();field(&mut a,b"x",b"c").unwrap();
        field(&mut b,b"x",b"a").unwrap();field(&mut b,b"x",b"bc").unwrap();assert_ne!(a.finish().sha256,b.finish().sha256);}
    #[test]fn domain(){let mut a=Canon::new(1000);let mut b=Canon::new(1000);field(&mut a,b"blocks",b"x").unwrap();field(&mut b,b"biomes",b"x").unwrap();assert_ne!(a.finish().sha256,b.finish().sha256);}
    #[test]fn palette_invariant(){assert_eq!(grid_digest(&g(vec![b"a".to_vec(),b"b".to_vec()],vec![0,1])),
        grid_digest(&g(vec![b"b".to_vec(),b"a".to_vec()],vec![1,0])));}
    #[test]fn full_state(){assert_ne!(grid_digest(&g(vec![b"a:p=0".to_vec()],vec![0,0])).sha256,
        grid_digest(&g(vec![b"a:p=1".to_vec()],vec![0,0])).sha256);}
    #[test]fn palette_bad(){let mut s=Canon::new(1024);assert!(grid(&mut s,b"blocks",&g(vec![b"a".to_vec()],vec![0,1])).is_err());}
    #[test]fn opaque_order(){let mut a=[OpaqueRecord{key:b"b".to_vec(),bytes:vec![2]},OpaqueRecord{key:b"a".to_vec(),bytes:vec![1]}];
        let mut b=[OpaqueRecord{key:b"a".to_vec(),bytes:vec![1]},OpaqueRecord{key:b"b".to_vec(),bytes:vec![2]}];
        let(mut x,mut y)=(Canon::new(1000),Canon::new(1000));opaque(&mut x,b"rows",&mut a).unwrap();opaque(&mut y,b"rows",&mut b).unwrap();assert_eq!(x.finish(),y.finish());}
    #[test]fn duplicate_opaque(){let mut s=Canon::new(1000);let mut rows=[OpaqueRecord{key:vec![1],bytes:vec![]},OpaqueRecord{key:vec![1],bytes:vec![2]}];assert!(opaque(&mut s,b"rows",&mut rows).is_err());}
    #[test]fn stream_chunking(){let(mut a,mut b)=(Canon::new(100),Canon::new(100));a.write(b"abc").unwrap();b.write(b"a").unwrap();b.write(b"bc").unwrap();assert_eq!(a.finish(),b.finish());}
    #[test]fn hash_known(){let mut s=Canon::new(100);s.write(b"abc").unwrap();let d=s.finish();assert_eq!(d.sha256,h(b"abc"));assert_eq!(d.fnv1a64,0xe71fa2190541574b);}
    #[test]fn hash_budget(){let mut s=Canon::new(2);assert!(s.write(b"abc").is_err());}
    #[test]fn percentiles(){assert_eq!(percentile(&[1000,2000,3000,4000],50),Some(2.0));assert_eq!(percentile(&[1000,2000,3000,4000],95),Some(4.0));assert_eq!(percentile(&[],99),None);}
    #[test]fn clock(){assert!(elapsed(9,8).is_err());assert_eq!(elapsed(9,9).unwrap(),0);}
    // Concrete saved-generation audit & snapshot load tests using real on-disk
    // manifests, preserved raw files, ARW streams, MC 26.3 block states/BE NBT,
    // and DisplayScene payloads (runs cross-platform on Windows and Unix).
    mod saved_generation_tests {
        use super::*;
        use std::collections::BTreeMap;
        use std::fs;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, Ordering};
        use arrow_protocol::nbt::{NbtCompound, NbtTag, encode_named_compound};
        use bytes::BytesMut;
        use glam::{DVec3, Quat, Vec3};
        use crate::arw::{
            container::{ArwArchiveInput, ArwFlags, InternedBlockEntity, ZlibCompressor, encode_archive},
            display_scene::{DisplaySceneEntity, SceneDisplayKind},
            migrate::{ArchiveRecord, DATA_VERSION_26_3, MigrationManifest, RawFileRecord, StorageProfile},
            runtime_bridge::{RuntimeBridgeError, SavedArwLoadLimits, load_saved_arw_snapshot},
            wal::BlockEntityNbtEncoding,
        };

        static SEQ: AtomicU64 = AtomicU64::new(0);
        struct SavedGenFixture {
            root: PathBuf,
            generation: String,
            source_fingerprint: Digest,
        }
        impl Drop for SavedGenFixture {
            fn drop(&mut self) {
                if let Err(e) = fs::remove_dir_all(&self.root) {
                    eprintln!("cli_bench fixture cleanup: {e}");
                }
            }
        }
        fn content_fp(files: &[RawFileRecord], dirs: &[String]) -> Digest {
            let mut h = Sha256::new();
            h.update(b"ARW-ANVIL-CONTENT-1");
            h.update((dirs.len() as u64).to_le_bytes());
            for d in dirs {
                h.update((d.len() as u64).to_le_bytes());
                h.update(d.as_bytes());
            }
            h.update((files.len() as u64).to_le_bytes());
            for f in files {
                h.update((f.relative_path.len() as u64).to_le_bytes());
                h.update(f.relative_path.as_bytes());
                h.update(f.bytes.to_le_bytes());
                h.update(f.sha256);
            }
            h.finalize().into()
        }
        fn build_saved_generation() -> SavedGenFixture {
            let root = loop {
                let p = std::env::temp_dir().join(format!(
                    "arw-audit-gen-{}-{}",
                    std::process::id(),
                    SEQ.fetch_add(1, Ordering::Relaxed)
                ));
                match fs::create_dir(&p) {
                    Ok(()) => break p,
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("{e}"),
                }
            };
            let generation = "g-audit-fixture-1".to_owned();
            let gen_dir = root.join("generations").join(&generation);
            let raw_region_dir = gen_dir.join("raw").join("region");
            fs::create_dir_all(&raw_region_dir).unwrap();

            let raw_bytes = vec![0x42u8; 8192];
            let raw_path = raw_region_dir.join("r.0.0.mca");
            fs::write(&raw_path, &raw_bytes).unwrap();
            let raw_sha: Digest = Sha256::digest(&raw_bytes).into();
            let raw_files = vec![RawFileRecord {
                relative_path: "region/r.0.0.mca".into(),
                bytes: raw_bytes.len() as u64,
                sha256: raw_sha,
                mtime_negative: false,
                mtime_seconds: 1,
                mtime_nanos: 0,
            }];
            let raw_dirs = vec!["region".to_owned()];
            let source_fingerprint = content_fp(&raw_files, &raw_dirs);

            let mut be_nbt = NbtCompound::new();
            be_nbt.insert("id", NbtTag::String("minecraft:chest".into()));
            be_nbt.insert("x", NbtTag::Int(2));
            be_nbt.insert("y", NbtTag::Int(64));
            be_nbt.insert("z", NbtTag::Int(3));
            let mut nbt_buf = BytesMut::new();
            encode_named_compound("", &be_nbt, &mut nbt_buf).unwrap();

            let display_scene = DisplayScene::from_entities(vec![DisplaySceneEntity {
                uuid: Some([0x11; 16]),
                kind: SceneDisplayKind::Text {
                    text_json: "{\"text\":\"AuditProp\"}".into(),
                    line_width: 120,
                    background: 0,
                    text_opacity: 255,
                    flags: 0,
                },
                pos: DVec3::new(4.0, 66.0, 4.0),
                yaw: 0.0,
                pitch: 0.0,
                translation: Vec3::ZERO,
                left_rotation: Quat::IDENTITY,
                right_rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
                view_range: 1.0,
                width: 1.0,
                height: 1.0,
                shadow_radius: 0.0,
                shadow_strength: 1.0,
                glow_color_override: None,
                brightness: None,
                billboard: 0,
                interpolation_duration: 0,
                teleport_duration: 0,
                tags: Vec::new(),
                passengers: Vec::new(),
                extra_nbt: Vec::new(),
            }]);
            let scene_bytes = display_scene.encode().unwrap();

            let mut block_sections: Vec<ChunkBlockSectionInput> =
                (0..24).map(|_| ChunkBlockSectionInput::Uniform(0)).collect();
            // Section index 8 corresponds to Y = 64..79 (min_section_y = -4 -> 64/16 + 4 = 8).
            block_sections[8] = ChunkBlockSectionInput::Uniform(1);

            let archive_input = ArwArchiveInput {
                flags: ArwFlags::MONOLITHIC
                    | ArwFlags::HAS_SOURCE_FINGERPRINT
                    | ArwFlags::HAS_DISPLAY_SCENE,
                data_version: DATA_VERSION_26_3,
                section_min_y: -4,
                section_count: 24,
                source_fingerprint,
                chunks: vec![ArwChunkInput {
                    cx: 0,
                    cz: 0,
                    block_palette: vec!["minecraft:air".into(), "minecraft:stone".into()],
                    block_sections,
                    biome_palette: vec!["minecraft:plains".into()],
                    biome_sections: (0..24).map(|_| ChunkBiomeSectionInput::Uniform(0)).collect(),
                    block_entities: vec![InternedBlockEntity {
                        x: 2,
                        y: 64,
                        z: 3,
                        id: "minecraft:chest".into(),
                        nbt_payload: nbt_buf.to_vec(),
                    }],
                    light_payload: None,
                    wire_payload: None,
                }],
                display_scene_bytes: Some(scene_bytes),
            };
            let (archive_bytes, build_stats) =
                encode_archive(&archive_input, &ZlibCompressor::default()).unwrap();
            let archive_sha: Digest = Sha256::digest(&archive_bytes).into();
            fs::write(gen_dir.join("world.arw"), &archive_bytes).unwrap();

            let anvil_bytes = raw_bytes.len() as u64;
            let arw_bytes = anvil_bytes + archive_bytes.len() as u64;
            let manifest = MigrationManifest {
                format_version: 1,
                generation: generation.clone(),
                source_generation: "anvil-fixture-src".into(),
                source_fingerprint,
                metadata_fingerprint: [0x22; 32],
                config_fingerprint: [0x33; 32],
                adapter_revision: [0x44; 32],
                data_version: DATA_VERSION_26_3,
                profile: StorageProfile::Archival,
                topology: TopologyKind::Monolithic,
                archives: vec![ArchiveRecord {
                    region: None,
                    relative_path: "world.arw".into(),
                    bytes: archive_bytes.len() as u64,
                    sha256: archive_sha,
                    chunk_count: 1,
                }],
                raw_files,
                raw_dirs,
                chunk_count: 1,
                total_sections: build_stats.total_sections,
                unique_sections: build_stats.unique_sections,
                display_count: 1,
                block_entity_count: 1,
                anvil_bytes,
                arw_bytes,
                base_wal_seq: 0,
            };
            let manifest_json = serde_json::to_vec(&manifest).unwrap();
            fs::write(gen_dir.join("generation.json"), &manifest_json).unwrap();
            fs::write(root.join("arw-manifest.json"), &manifest_json).unwrap();

            SavedGenFixture {
                root,
                generation,
                source_fingerprint,
            }
        }
        fn biome_registry() -> BTreeMap<String, i32> {
            BTreeMap::from([("minecraft:plains".into(), 0)])
        }

        #[test]
        fn audit_existing_generation_and_load_saved_snapshot_roundtrip() {
            let f = build_saved_generation();
            let comp = ZlibCompressor::default();
            let cfg = GenerationAuditConfig::default();
            let r1 = audit_existing_generation(&f.root, &comp, &cfg).unwrap();
            let r2 = audit_existing_generation(&f.root, &comp, &cfg).unwrap();
            assert_eq!(r1.generation, f.generation);
            assert_eq!(r1.source_fingerprint, f.source_fingerprint);
            assert_eq!(r1.chunks, 1);
            assert_eq!(r1.sections, 24);
            assert_eq!(r1.block_entities, 1);
            assert_eq!(r1.display_entities, 1);
            assert_eq!(r1.archive_count, 1);
            assert_eq!(r1.raw_file_count, 1);
            assert!(r1.raw_bundle_verified_against_manifest);
            assert_eq!(r1.generation_payload_bytes, r1.raw_bytes + r1.archive_bytes);
            assert!(r1.observed_archive_read_decode_p50_us.is_some());
            assert_eq!(r1.normalized_snapshot, r2.normalized_snapshot);

            let snapshot = load_saved_arw_snapshot(
                &f.root,
                &biome_registry(),
                BlockEntityNbtEncoding::NamedFull,
                None,
                &SavedArwLoadLimits::default(),
                &comp,
            )
            .unwrap();
            assert_eq!(snapshot.manifest_sha256, r1.manifest_sha256);
            assert_eq!(snapshot.source_fingerprint, f.source_fingerprint);
            assert_eq!(snapshot.stored_base_wal_seq, 0);
            assert_eq!(snapshot.loaded.chunks.len(), 1);
            assert_eq!(snapshot.display_index.len(), 1);
            let stone_id = arrow_protocol::generated::blocks::resolve_block_state("minecraft:stone", &[]).unwrap() as u32;
            assert!(snapshot.loaded.get_chunk(0, 0).is_some());
            assert_eq!(snapshot.loaded.collision.get_block_state(0, 64, 0), stone_id);
            assert_eq!(snapshot.loaded.chunk_block_entities(0, 0).len(), 1);
        }

        #[test]
        fn audit_existing_generation_rejects_raw_and_archive_tamper() {
            let comp = ZlibCompressor::default();
            let cfg = GenerationAuditConfig::default();

            // Tamper preserved raw file.
            let f_raw = build_saved_generation();
            let raw_file = f_raw.root.join("generations").join(&f_raw.generation).join("raw/region/r.0.0.mca");
            let mut raw = fs::read(&raw_file).unwrap();
            raw[0] ^= 0xFF;
            fs::write(&raw_file, raw).unwrap();
            assert!(matches!(audit_existing_generation(&f_raw.root, &comp, &cfg), Err(BenchError::Source(_))));
            assert!(load_saved_arw_snapshot(
                &f_raw.root,
                &biome_registry(),
                BlockEntityNbtEncoding::NamedFull,
                None,
                &SavedArwLoadLimits::default(),
                &comp,
            )
            .is_err());

            // Tamper ARW archive byte.
            let f_arw = build_saved_generation();
            let arw_file = f_arw.root.join("generations").join(&f_arw.generation).join("world.arw");
            let mut bytes = fs::read(&arw_file).unwrap();
            let last = bytes.len() - 1;
            bytes[last] ^= 0xFF;
            fs::write(&arw_file, bytes).unwrap();
            assert!(matches!(audit_existing_generation(&f_arw.root, &comp, &cfg), Err(BenchError::Source(_))));
            assert!(load_saved_arw_snapshot(
                &f_arw.root,
                &biome_registry(),
                BlockEntityNbtEncoding::NamedFull,
                None,
                &SavedArwLoadLimits::default(),
                &comp,
            )
            .is_err());

            // Unexpected extra WAL artifact inside immutable generation directory.
            let f_wal = build_saved_generation();
            let wal_file = f_wal.root.join("generations").join(&f_wal.generation).join("world.arw.wal");
            fs::write(&wal_file, b"stray-wal").unwrap();
            assert!(matches!(audit_existing_generation(&f_wal.root, &comp, &cfg), Err(BenchError::Source(_))));
            assert!(load_saved_arw_snapshot(
                &f_wal.root,
                &biome_registry(),
                BlockEntityNbtEncoding::NamedFull,
                None,
                &SavedArwLoadLimits::default(),
                &comp,
            )
            .is_err());
        }

        #[test]
        fn audit_existing_generation_rejects_stale_source_fingerprint() {
            let f = build_saved_generation();
            let comp = ZlibCompressor::default();
            let stale_cfg = GenerationAuditConfig {
                expected_source_fingerprint: Some([0xEE; 32]),
                ..GenerationAuditConfig::default()
            };
            assert_eq!(audit_existing_generation(&f.root, &comp, &stale_cfg).unwrap_err(), BenchError::Stale);

            let matching_cfg = GenerationAuditConfig {
                expected_source_fingerprint: Some(f.source_fingerprint),
                ..GenerationAuditConfig::default()
            };
            assert!(audit_existing_generation(&f.root, &comp, &matching_cfg).is_ok());
        }

        #[test]
        fn audit_existing_generation_and_load_snapshot_reject_budget_exceeded() {
            let f = build_saved_generation();
            let comp = ZlibCompressor::default();

            let tiny_world_budget = GenerationAuditConfig {
                max_chunk_canonical_bytes: 16,
                max_world_canonical_bytes: 16,
                ..GenerationAuditConfig::default()
            };
            assert_eq!(
                audit_existing_generation(&f.root, &comp, &tiny_world_budget).unwrap_err(),
                BenchError::Budget
            );

            let tiny_archive_budget = GenerationAuditConfig {
                max_archive_bytes: 1,
                max_total_archive_bytes: 1,
                ..GenerationAuditConfig::default()
            };
            assert!(matches!(
                audit_existing_generation(&f.root, &comp, &tiny_archive_budget),
                Err(BenchError::Source(_))
            ));

            let tiny_raw_budget = GenerationAuditConfig {
                max_member_bytes: 1,
                max_raw_bytes: 1,
                ..GenerationAuditConfig::default()
            };
            assert!(matches!(
                audit_existing_generation(&f.root, &comp, &tiny_raw_budget),
                Err(BenchError::Source(_))
            ));

            let tiny_bake = SavedArwLoadLimits {
                max_bake_cells: 1,
                ..SavedArwLoadLimits::default()
            };
            assert!(matches!(
                load_saved_arw_snapshot(
                    &f.root,
                    &biome_registry(),
                    BlockEntityNbtEncoding::NamedFull,
                    None,
                    &tiny_bake,
                    &comp,
                ),
                Err(RuntimeBridgeError::Invalid(_))
            ));

            // Missing biome from registry rejected on load_saved_arw_snapshot.
            let wrong_biomes = BTreeMap::from([("minecraft:desert".into(), 0)]);
            assert!(matches!(
                load_saved_arw_snapshot(
                    &f.root,
                    &wrong_biomes,
                    BlockEntityNbtEncoding::NamedFull,
                    None,
                    &SavedArwLoadLimits::default(),
                    &comp,
                ),
                Err(RuntimeBridgeError::Invalid(_))
            ));
        }
    }
}
