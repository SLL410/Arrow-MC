use arrow_world::{anvil::DecodedChunk, types::SECTION_VOLUME, worldgen::{OverworldGenerator, WorldgenAssets},
 worldgen_features::{DecorationRegion, FeatureSorter, OfficialFeatureData, decorate_sorted_region}, worldgen_p1::{StructurePlanner,BeardPiece,BeardJunction,BeardifierDensity,P1Box,TerrainAdaptation as A}, worldgen_dims_structures::{NetherGenerator,EndGenerator}};
use rayon::prelude::*; use sha2::{Digest, Sha256}; use std::{collections::BTreeMap, path::Path};
fn hc(h: &mut Sha256, c: &DecodedChunk) { for s in &c.sections { for i in 0..SECTION_VOLUME { h.update(s.get_block_by_index(i).to_le_bytes()); }
 for y in 0..4 { for z in 0..4 { for x in 0..4 { h.update(s.biomes.get_biome(x,y,z).as_bytes()); h.update([0]); }}}} }
fn main() {
 let g = std::env::var("ARROW_OFFICIAL_GENERATED").unwrap(); let g = Path::new(&g);
 let (jar, rep) = (g.join("server.jar"), g.join("reports"));
 let assets = WorldgenAssets::load(&jar, &rep).unwrap();
 let data = OfficialFeatureData::load(&assets, &jar, &rep).unwrap(); let sorter = FeatureSorter::overworld(&data).unwrap();
 for seed in [12345i64, -987_654_321_012, 0, 777, i64::MIN, 4_242_424_242] {
  let gen_ = OverworldGenerator::new(&assets, seed).unwrap();
  for (ax, az) in [(0, 0), (-18, 20), (-1000, 777), (30_000, -30_000), (250, 250)] {
   const N: i32 = 7;
   let co: Vec<(i32,i32)> = (0..N).flat_map(|x| (0..N).map(move |z| (ax+x, az+z))).collect();
   let out: Vec<_> = co.par_iter().map(|&(x,z)| {
     let t = gen_.generate_chunk_with_updates(x,z).map_err(|e| e.to_string()); let c = gen_.generate_chunk_carved(x,z,None).map_err(|e| e.to_string());
     let f = |r: &Result<arrow_world::worldgen::GeneratedOverworldChunk,String>| { let mut h = Sha256::new(); match r { Ok(r) => { hc(&mut h,&r.chunk); for p in &r.fluid_updates { for v in p { h.update(v.to_le_bytes()); } } }, Err(e) => h.update(e.as_bytes()) } format!("{:x}", h.finalize()) };
     let (a,b) = (f(&t), f(&c)); ((x,z), a, b, c.map(|c| c.chunk)) }).collect();
   for (p,a,b,_) in &out { println!("T {seed} {p:?} {a}\nC {seed} {p:?} {b}"); }
   let m: BTreeMap<(i32,i32),DecodedChunk> = out.into_iter().filter_map(|(p,_,_,c)| c.ok().map(|c| (p,c))).collect();
   let inner: Vec<_> = co.iter().copied().filter(|&(x,z)| x>ax && z>az && x<ax+N-1 && z<az+N-1).collect();
   let dec: Vec<_> = inner.par_iter().map(|&(x,z)| {
     let mut r = BTreeMap::new(); for dx in -1..=1 { for dz in -1..=1 { let p=(x+dx,z+dz); r.insert(p, m[&p].clone()); } }
     let mut r = DecorationRegion::new(r, 63).unwrap(); let rep = decorate_sorted_region(&data, &mut r, seed, (x,z), &sorter);
     let mut h = Sha256::new(); for c in r.chunks().values() { hc(&mut h,c); } h.update(format!("{:?}", r.postprocessing())); 
     let (n,s) = match &rep { Ok(r) => (r.placed, format!("{r:?}")), Err(e) => (0, e.to_string()) }; h.update(s); format!("D {seed} {:?} placed={n} {:x}", (x,z), h.finalize()) }).collect();
   for d in dec { println!("{d}"); }
   let (x,z)=inner[7]; let mut pl = StructurePlanner::new(&gen_);
   let p = pl.plan_chunk_structures(seed, x, z); println!("S {seed} {:?} {:x}", (x,z), Sha256::digest(format!("{p:?}")));
  } }
 // structure-adjusted overworld terrain, one piece of each adaptation per chunk
 let g = OverworldGenerator::new(&assets, 12345).unwrap();
 let co: Vec<(i32,i32)> = (0..10).flat_map(|x| (0..10).map(move |z| (x*3-15, z*3+10))).collect();
 let v: Vec<String> = co.par_iter().map(|&(x,z)| { let (bx,bz)=(x*16,z*16); let k=(x+z).rem_euclid(4); let y = 20 + (x*7+z*5).rem_euclid(70);
   let ad=[A::Bury,A::BeardThin,A::BeardBox,A::Encapsulate][k as usize];
   let b = BeardifierDensity::from_actual_pieces(vec![BeardPiece{bounds:P1Box::half_open([bx+3,y,bz-4],[bx+12,y+9,bz+9]).unwrap(),ground_level_delta:1,adaptation:ad}], vec![BeardJunction{source_x:bx+13,source_ground_y:y,source_z:bz+11}]);
   let r=g.generate_chunk_with_structures(x,z,&b).unwrap(); let plain=g.generate_chunk_carved(x,z,None).unwrap();
   let mut h=Sha256::new(); hc(&mut h,&r.chunk); let mut p=Sha256::new(); hc(&mut p,&plain.chunk); let (h,p)=(h.finalize(),p.finalize());
   format!("B {x} {z} changed={} {h:x}", h!=p) }).collect(); for l in v { println!("{l}"); }
 for seed in [12345i64, -42] { let n=NetherGenerator::new(&assets,seed).unwrap(); let e=EndGenerator::new(&assets,seed).unwrap();
   let v: Vec<String> = (0..64i32).into_par_iter().map(|i| { let (x,z)=(i%8-3,i/8-3); let a=n.generate_chunk(x,z).map(|c| format!("{:x}",Sha256::digest(format!("{c:?}")))); 
     let b=e.generate_chunk(x*9,z*9).map(|c| format!("{:x}",Sha256::digest(format!("{c:?}")))); format!("N {seed} {x} {z} {a:?}\nE {seed} {x} {z} {b:?}") }).collect(); for l in v { println!("{l}"); } }
}
