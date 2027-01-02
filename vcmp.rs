use arrow_world::{WorldgenHeights, anvil::{DecodedChunk, load_region_dir, parse_region_compounds}, worldgen::{OverworldGenerator, WorldgenAssets},
 worldgen_features::{DecorationRegion, FeatureSorter, OfficialFeatureData, decorate_sorted_region}};
use rayon::prelude::*; use std::{collections::{BTreeMap, BTreeSet, HashMap}, path::Path};
const MIN: i32 = -64;
fn main() {
 let g = std::env::var("ARROW_OFFICIAL_GENERATED").unwrap(); let g = Path::new(&g); let (jar, rep) = (g.join("server.jar"), g.join("reports"));
 let dir = std::env::args().nth(1).unwrap(); let dir = Path::new(&dir); let seed: i64 = std::env::args().nth(2).unwrap().parse().unwrap();
 let blocks: serde_json::Value = serde_json::from_slice(&std::fs::read(rep.join("blocks.json")).unwrap()).unwrap();
 let mut name: HashMap<u32, (String, String)> = HashMap::new();
 for (n, b) in blocks.as_object().unwrap() { for s in b["states"].as_array().unwrap() { name.insert(s["id"].as_u64().unwrap() as u32, (n.trim_start_matches("minecraft:").into(), s.get("properties").map(|p| p.to_string()).unwrap_or_default())); } }
 let van = load_region_dir(dir).unwrap(); let mut full = BTreeSet::new(); let mut stru = BTreeSet::new();
 for f in std::fs::read_dir(dir).unwrap() { for c in parse_region_compounds(&std::fs::read(f.unwrap().path()).unwrap()).unwrap() {
   let p = (c.get_int("xPos").unwrap(), c.get_int("zPos").unwrap());
   if format!("{:?}", c.get("Status")).contains("minecraft:full") { full.insert(p); }
   if c.get_compound("structures").and_then(|s| s.get_compound("References")).is_some_and(|r| !r.is_empty()) { stru.insert(p); } } }
 eprintln!("vanilla chunks {} full {} with structures {}", van.len(), full.len(), stru.len());
 let assets = WorldgenAssets::load(&jar, &rep).unwrap(); let data = OfficialFeatureData::load(&assets, &jar, &rep).unwrap(); let sorter = FeatureSorter::overworld(&data).unwrap(); let gen_ = OverworldGenerator::new(&assets, seed).unwrap();
 let areas = [(-4,-4),(-22,16),(-1004,773),(29996,-30004),(246,246)];
 let res: Vec<_> = areas.par_iter().map(|&(ax,az)| {
  let co: Vec<(i32,i32)> = (0..16).flat_map(|x| (0..16).map(move |z| (ax+x,az+z))).collect();
  let carved: BTreeMap<(i32,i32),DecodedChunk> = co.par_iter().map(|&(x,z)| ((x,z), gen_.generate_chunk_carved(x,z,None).unwrap().chunk)).collect();
  let wg: BTreeMap<(i32,i32),WorldgenHeights> = carved.iter().map(|(k,c)| (*k, WorldgenHeights::capture(c).unwrap())).collect();
  let mut w = carved.clone(); let mut errs: BTreeMap<String,usize> = BTreeMap::new(); let mut placed = 0;
  for x in ax+1..ax+15 { for z in az+1..az+15 { let mut m = BTreeMap::new(); for dx in -1..=1 { for dz in -1..=1 { let p=(x+dx,z+dz); m.insert(p, w.remove(&p).unwrap()); } }
    let mut r = DecorationRegion::new(m, 63).unwrap().with_worldgen_heights((-1..=1).flat_map(|dx| (-1..=1).map(move |dz| (x+dx,z+dz))).map(|p| (p, wg[&p].clone())).collect()).unwrap(); match decorate_sorted_region(&data,&mut r,seed,(x,z),&sorter) { Ok(rep) => { placed += rep.placed; for e in rep.errors { *errs.entry(format!("{} | {}", e.placed_feature, e.error.chars().take(90).collect::<String>())).or_default() += 1; } }, Err(e) => { *errs.entry(format!("WHOLE {e}")).or_default() += 1; } }
    w.extend(r.into_parts().0); } }
  (ax, az, carved, w, errs, placed) }).collect();
 let mut errs: BTreeMap<String,usize> = BTreeMap::new(); for r in &res { for (k,v) in &r.4 { *errs.entry(k.clone()).or_default() += v; } }
 for (label, which) in [("CARVED", 0), ("DECORATED", 1)] { let mut pairs: BTreeMap<(String,String),usize> = BTreeMap::new(); let mut props: BTreeMap<String,usize> = BTreeMap::new();
  for (ax,az,c,w,_,placed) in &res { let (mut tot, mut bad, mut badn, mut biome, mut n, mut exact) = (0usize,0usize,0usize,0usize,0,0);
   for x in ax+2..ax+14 { for z in az+2..az+14 { let p=(x,z); if stru.contains(&p) || !full.contains(&p) { continue; } n += 1; let (v,o) = (&van[&p], if which==0 { &c[&p] } else { &w[&p] }); let b0 = bad;
     for s in 0..24 { for i in 0..4096 { let (a,b) = (v.sections[s].get_block_by_index(i), o.sections[s].get_block_by_index(i)); tot += 1; if a != b { bad += 1; let (na,nb) = (&name[&a], &name[&b]); if na.0 == nb.0 { *props.entry(format!("{} v{} o{}", na.0, na.1, nb.1)).or_default() += 1; } else { badn += 1; *pairs.entry((na.0.clone(), nb.0.clone())).or_default() += 1; } } }
       for i in 0..64 { if v.sections[s].biomes.get_biome(i&3,i>>4,(i>>2)&3) != o.sections[s].biomes.get_biome(i&3,i>>4,(i>>2)&3) { biome += 1; } } }
     if bad == b0 { exact += 1; } } }
   println!("{label} area ({ax},{az}) chunks {n} exact {exact} blocks {tot} differ {bad} ({:.4}%) other-block {badn} biome-cells {biome} placed {placed}", 100.0*bad as f64/tot.max(1) as f64); }
  let mut v: Vec<_> = pairs.into_iter().collect(); v.sort_by_key(|x| std::cmp::Reverse(x.1)); println!("{label} top vanilla<-ours:"); for ((a,b),c) in v.iter().take(45) { println!("  {c:>7} {a} <- {b}"); }
  let mut v: Vec<_> = props.into_iter().collect(); v.sort_by_key(|x| std::cmp::Reverse(x.1)); if which==1 { println!("{label} same block, other properties:"); for (a,c) in v.iter().take(14) { println!("  {c:>7} {}", a.chars().take(190).collect::<String>()); } } }
 if let Ok(other) = std::env::var("STABLE") { // only blocks on which two vanilla runs (other chunk order) agree
  let alt = load_region_dir(Path::new(&other)).unwrap(); let (mut n,mut exact,mut tot,mut noise)=(0,0,0usize,0usize); let mut pairs: BTreeMap<(String,String),usize> = BTreeMap::new();
  for (ax,az,_,w,_,_) in &res { for x in ax+2..ax+14 { for z in az+2..az+14 { let p=(x,z); if stru.contains(&p) || !full.contains(&p) { continue; } let Some(b) = alt.get(&p) else { continue }; n+=1; let t0=tot;
   for s in 0..24 { for i in 0..4096 { let (v,u,o)=(van[&p].sections[s].get_block_by_index(i),b.sections[s].get_block_by_index(i),w[&p].sections[s].get_block_by_index(i)); if v!=u { noise+=1; } else if v!=o { tot+=1; *pairs.entry((name[&v].0.clone(),name[&o].0.clone())).or_default()+=1; } } } if tot==t0 { exact+=1; } } } }
  println!("STABLE chunks {n} exact {exact} differ {tot} (vanilla differs from itself in {noise})"); let mut v: Vec<_>=pairs.into_iter().collect(); v.sort_by_key(|x| std::cmp::Reverse(x.1)); println!("STABLE top vanilla<-ours:"); for ((a,b),c) in v.iter().take(45) { println!("  {c:>7} {a} <- {b}"); } }
 { // block grids of the compared chunks, to judge one build against another
  let mut grid: Vec<u32> = Vec::new(); let mut vg: Vec<u32> = Vec::new();
  for (ax,az,_,w,_,_) in &res { for x in ax+2..ax+14 { for z in az+2..az+14 { let p=(x,z); if stru.contains(&p) || !full.contains(&p) { continue; } for s in 0..24 { for i in 0..4096 { grid.push(w[&p].sections[s].get_block_by_index(i)); vg.push(van[&p].sections[s].get_block_by_index(i)); } } } } }
  if let Ok(p) = std::env::var("DUMP") { std::fs::write(p, grid.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>()).unwrap(); }
  if let Ok(p) = std::env::var("OTHER") { let o = std::fs::read(p).unwrap(); let o: Vec<u32> = o.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect(); assert_eq!(o.len(), grid.len());
   let mut t: BTreeMap<(String,&str),usize> = BTreeMap::new(); let mut sum=[0usize;3];
   for ((&n,&b),&v) in grid.iter().zip(&o).zip(&vg) { if n==b { continue; } let k = if n==v {0} else if b==v {1} else {2}; sum[k]+=1; let nm = if matches!(name[&n].0.as_str(),"air"|"water"|"cave_air") { format!("({} removed)", name[&b].0) } else { name[&n].0.clone() }; *t.entry((nm, ["FIXED","BROKEN","still wrong"][k])).or_default() += 1; }
   println!("CHANGED vs other build: fixed {} broken {} still wrong {}", sum[0], sum[1], sum[2]); let names: BTreeSet<String> = t.keys().map(|k| k.0.clone()).collect(); let mut rows: Vec<_> = names.iter().map(|n| { let g=|k| t.get(&(n.clone(),k)).copied().unwrap_or(0); (g("FIXED"),g("BROKEN"),g("still wrong"),n.clone()) }).collect(); rows.sort_by_key(|r| std::cmp::Reverse(r.0+r.1+r.2)); for r in rows.iter().take(45) { println!("  ok {:>6} broke {:>6} wrong {:>6}  {}", r.0,r.1,r.2,r.3); } } }
 println!("errors by feature:"); let mut v: Vec<_> = errs.into_iter().collect(); v.sort_by_key(|x| std::cmp::Reverse(x.1)); for (a,c) in v.iter().take(40) { println!("  {c:>6} {a}"); }
 let _ = MIN; }
