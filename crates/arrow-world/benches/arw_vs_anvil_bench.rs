#![forbid(unsafe_code)]
//! Standalone std-only synthetic benchmark orchestration. A real native
//! adapter must bind actual Anvil zlib and ARW palette/RLE+zstd implementations.
//! No substitute compressor, world files, cache flushing or invented results.
//! Register main as a harness=false bench (or adapt existing Cargo harness).
use std::{collections::BTreeSet, fmt::Write as _, hint::black_box, time::Instant};

const SECTIONS: usize = 24;
const MIN_Y: i32 = -4;
const CELLS: usize = 4096;
const BIOMES: usize = 64;
const DISPLAYS: usize = 500;
const MAX_CHUNKS: usize = 32;
const MAX_REPEATS: usize = 64;
const MAX_ARTIFACT: u64 = 256 * 1024 * 1024;
const MAX_RAW_COMPARE: u64 = 64 * 1024 * 1024;
const STATES: [&str; 9] = [
    "minecraft:air",
    "minecraft:bedrock",
    "minecraft:deepslate",
    "minecraft:stone",
    "minecraft:dirt",
    "minecraft:grass_block[snowy=false]",
    "minecraft:water[level=0]",
    "minecraft:smooth_stone",
    "minecraft:glass",
];
const BIOME_KEYS: [&str; 3] = ["minecraft:plains", "minecraft:forest", "minecraft:river"];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchError {
    Invalid,
    Budget,
    Stale,
    MissingAdapter,
    Parity,
    Codec,
    Measurement,
}
pub type BenchResult<T> = Result<T, BenchError>;
use BenchError as E;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scenario {
    Overworld,
    SkyLobby,
    DisplayArena,
}
impl Scenario {
    fn name(self) -> &'static str {
        match self {
            Self::Overworld => "overworld",
            Self::SkyLobby => "sky_lobby",
            Self::DisplayArena => "display_arena",
        }
    }
    fn base(self) -> (i32, i32) {
        match self {
            Self::Overworld => (-32, 0),
            Self::SkyLobby => (0, 0),
            Self::DisplayArena => (32, 0),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Coord {
    pub x: i32,
    pub z: i32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub y: i32,
    pub states: Vec<u8>,
    pub biomes: Vec<u8>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisplayPayload {
    Block(u8),
    Text(String),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Display {
    pub id: u128,
    pub pos: [i64; 3],
    pub scale: [u16; 3],
    pub payload: DisplayPayload,
} // pos Q4 blocks, scale Q8
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunk {
    pub coord: Coord,
    pub sections: Vec<Section>,
    pub displays: Vec<Display>,
}
pub struct Fixture {
    pub scenario: Scenario,
    pub seed: u64,
    pub chunks: Vec<Chunk>,
}
#[derive(Clone, Copy)]
pub struct Config {
    pub seed: u64,
    pub chunks: usize,
    pub repeats: usize,
    pub warmups: usize,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            seed: 0x263,
            chunks: 8,
            repeats: 8,
            warmups: 2,
        }
    }
}
impl Config {
    fn valid(self) -> bool {
        (1..=MAX_CHUNKS).contains(&self.chunks)
            && (1..=MAX_REPEATS).contains(&self.repeats)
            && self.warmups <= 16
    }
}
fn mix(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58476d1ce4e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        mix(self.0)
    }
    fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = (self.next() % (i as u64 + 1)) as usize;
            v.swap(i, j);
        }
    }
}
fn hash3(seed: u64, x: i32, y: i32, z: i32) -> u64 {
    mix(seed
        ^ (x as i64 as u64).wrapping_mul(0x9e3779b97f4a7c15)
        ^ (y as i64 as u64).rotate_left(19)
        ^ (z as i64 as u64).wrapping_mul(0xd6e8feb86659fd93))
}
fn height(seed: u64, x: i32, z: i32) -> i32 {
    // Bilinear coarse integer terrain; coherent across adjacent chunks.
    let (cx, cz, fx, fz) = (
        x.div_euclid(16),
        z.div_euclid(16),
        x.rem_euclid(16),
        z.rem_euclid(16),
    );
    let h = |a, b| 48 + (hash3(seed, a, 0, b) % 41) as i32;
    let a = h(cx, cz) * (16 - fx) + h(cx + 1, cz) * fx;
    let b = h(cx, cz + 1) * (16 - fx) + h(cx + 1, cz + 1) * fx;
    (a * (16 - fz) + b * fz) / 256
}
fn state(s: Scenario, seed: u64, x: i32, y: i32, z: i32) -> u8 {
    match s {
        Scenario::Overworld => {
            let h = height(seed, x, z);
            if y == -64 {
                1
            } else if y < h - 4 {
                if y > -55
                    && y < h - 8
                    && hash3(seed, x.div_euclid(3), y.div_euclid(3), z.div_euclid(3))
                        .is_multiple_of(43)
                {
                    0
                } else if y < 0 {
                    2
                } else {
                    3
                }
            } else if y < h {
                4
            } else if y == h {
                5
            } else if y <= 63 {
                6
            } else {
                0
            }
        }
        Scenario::SkyLobby => {
            if y == 80 && (x.rem_euclid(8) != 0 || z.rem_euclid(8) != 0) {
                7
            } else if y == 81 && (x.rem_euclid(16) == 0 || z.rem_euclid(16) == 0) {
                8
            } else {
                0
            }
        }
        Scenario::DisplayArena => {
            if y == 64 {
                7
            } else if y == 65 && x.rem_euclid(16) == 0 && z.rem_euclid(16) == 0 {
                8
            } else {
                0
            }
        }
    }
}
pub fn generate(scenario: Scenario, c: Config) -> BenchResult<Fixture> {
    if !c.valid() {
        return Err(E::Budget);
    }
    let (bx, bz) = scenario.base();
    let mut chunks = Vec::with_capacity(c.chunks);
    for n in 0..c.chunks {
        let coord = Coord {
            x: bx + (n % 8) as i32,
            z: bz + (n / 8) as i32,
        };
        let mut sections = Vec::with_capacity(SECTIONS);
        for sy in MIN_Y..MIN_Y + SECTIONS as i32 {
            let mut states = Vec::with_capacity(CELLS);
            let mut biomes = Vec::with_capacity(BIOMES);
            for y in 0..16 {
                for z in 0..16 {
                    for x in 0..16 {
                        states.push(state(
                            scenario,
                            c.seed,
                            coord.x * 16 + x,
                            sy * 16 + y,
                            coord.z * 16 + z,
                        ));
                    }
                }
            }
            for _y in 0..4 {
                for z in 0..4 {
                    for x in 0..4 {
                        biomes.push(if scenario == Scenario::Overworld {
                            (hash3(c.seed, coord.x * 4 + x, 0, coord.z * 4 + z) % 3) as u8
                        } else {
                            0
                        });
                    }
                }
            }
            sections.push(Section {
                y: sy,
                states,
                biomes,
            });
        }
        let mut displays = Vec::new();
        if scenario == Scenario::DisplayArena {
            let mut r = Rng(hash3(c.seed, coord.x, 0, coord.z));
            for i in 0..DISPLAYS {
                let id = ((coord.x as u32 as u128) << 80)
                    | ((coord.z as u32 as u128) << 48)
                    | (i as u128 + 1);
                displays.push(Display {
                    id,
                    pos: [
                        i64::from(coord.x) * 256 + (r.next() % 256) as i64,
                        66 * 16 + (r.next() % 64) as i64,
                        i64::from(coord.z) * 256 + (r.next() % 256) as i64,
                    ],
                    scale: [256, 256, 256],
                    payload: if i % 2 == 0 {
                        DisplayPayload::Block(7)
                    } else {
                        DisplayPayload::Text(format!("fixture-{i}"))
                    },
                });
            }
        }
        chunks.push(Chunk {
            coord,
            sections,
            displays,
        });
    }
    Ok(Fixture {
        scenario,
        seed: c.seed,
        chunks,
    })
}
// Logical state/biome IDs are indices in THE FIXTURE dictionary only, not
// actual registry state IDs. Native adapters must resolve exact names and
// fail if a state/property cannot be represented. Includes expanded sections
// and ordered block/text display data, not claim of vanilla world parity.
fn frame(out: &mut Vec<u8>, v: &[u8]) {
    out.extend_from_slice(&(v.len() as u32).to_le_bytes());
    out.extend_from_slice(v);
}
fn canonical(c: &Chunk) -> BenchResult<Vec<u8>> {
    if c.sections.len() != SECTIONS || c.displays.len() > DISPLAYS {
        return Err(E::Parity);
    }
    let mut b = Vec::with_capacity(SECTIONS * (CELLS + BIOMES) + 32_768);
    frame(&mut b, b"arrow-synthetic-expanded-v1");
    for k in STATES.into_iter().chain(BIOME_KEYS) {
        frame(&mut b, k.as_bytes());
    }
    b.extend_from_slice(&c.coord.x.to_le_bytes());
    b.extend_from_slice(&c.coord.z.to_le_bytes());
    for (i, s) in c.sections.iter().enumerate() {
        if s.y != MIN_Y + i as i32
            || s.states.len() != CELLS
            || s.biomes.len() != BIOMES
            || s.states.iter().any(|&x| x as usize >= STATES.len())
            || s.biomes.iter().any(|&x| x as usize >= BIOME_KEYS.len())
        {
            return Err(E::Parity);
        }
        b.extend_from_slice(&s.y.to_le_bytes());
        frame(&mut b, &s.states);
        frame(&mut b, &s.biomes);
    }
    let mut displays: Vec<_> = c.displays.iter().collect();
    displays.sort_by_key(|x| x.id);
    b.extend_from_slice(&(displays.len() as u32).to_le_bytes());
    let mut seen = BTreeSet::new();
    for d in displays {
        if d.id == 0 || !seen.insert(d.id) || d.pos.iter().any(|p| p.abs_diff(0) > 1_000_000_000) {
            return Err(E::Parity);
        }
        b.extend_from_slice(&d.id.to_le_bytes());
        for x in d.pos {
            b.extend_from_slice(&x.to_le_bytes());
        }
        for s in d.scale {
            b.extend_from_slice(&s.to_le_bytes());
        }
        match &d.payload {
            DisplayPayload::Block(x) if (*x as usize) < STATES.len() => {
                b.extend([0, *x]);
            }
            DisplayPayload::Text(t) if t.len() <= 256 => {
                b.push(1);
                frame(&mut b, t.as_bytes());
            }
            _ => return Err(E::Parity),
        }
    }
    Ok(b)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Digest {
    pub sha256: [u8; 32],
    pub fnv1a64: u64,
}
fn digest(b: &[u8]) -> Digest {
    let f = b.iter().fold(0xcbf29ce484222325u64, |h, x| {
        (h ^ u64::from(*x)).wrapping_mul(0x100000001b3)
    });
    Digest {
        sha256: sha256(b),
        fnv1a64: f,
    }
}
fn fixture_digest(f: &Fixture) -> BenchResult<(Digest, u64)> {
    if f.chunks.is_empty() || f.chunks.len() > MAX_CHUNKS {
        return Err(E::Budget);
    }
    let mut b = Vec::new();
    frame(&mut b, b"fixture-manifest-v1");
    frame(&mut b, f.scenario.name().as_bytes());
    b.extend(f.seed.to_le_bytes());
    let mut chunks: Vec<_> = f.chunks.iter().collect();
    chunks.sort_by_key(|x| x.coord);
    let (mut bytes, mut last) = (0u64, None);
    for c in chunks {
        if last == Some(c.coord) {
            return Err(E::Parity);
        }
        last = Some(c.coord);
        let raw = canonical(c)?;
        if (f.scenario == Scenario::DisplayArena && c.displays.len() != DISPLAYS)
            || (f.scenario != Scenario::DisplayArena && !c.displays.is_empty())
        {
            return Err(E::Parity);
        }
        bytes = bytes.checked_add(raw.len() as u64).ok_or(E::Budget)?;
        let d = digest(&raw);
        b.extend(c.coord.x.to_le_bytes());
        b.extend(c.coord.z.to_le_bytes());
        b.extend(d.sha256);
        b.extend(d.fnv1a64.to_le_bytes());
    }
    Ok((digest(&b), bytes))
}
fn same(expected: &Chunk, got: &Chunk) -> BenchResult<()> {
    let a = canonical(expected)?;
    let b = canonical(got)?;
    // Canonical exact bytes first; SHA primary reporting, FNV diagnostic only.
    if a != b || digest(&a) != digest(&b) {
        Err(E::Parity)
    } else {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    AnvilZlib,
    ArwPaletteZstd,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StorageFence {
    pub generation: u128,
    pub revision: u64,
    pub registry_epoch: u64,
    pub fixture: Digest,
}
#[derive(Clone, Copy)]
pub struct AllocatedSize {
    pub bytes: u64,
    pub measurement_basis: u128,
}
#[derive(Clone, Copy)]
pub struct Sizes {
    pub raw_native_payload: Option<u64>,
    pub compressed_payload: u64,
    pub index_metadata: u64,
    pub wal: u64,
    pub retained_original: u64,
    pub logical_total: u64,
    pub allocated: Option<AllocatedSize>,
}
impl Sizes {
    fn validate(self) -> BenchResult<()> {
        let sum = self
            .compressed_payload
            .checked_add(self.index_metadata)
            .and_then(|x| x.checked_add(self.wal))
            .and_then(|x| x.checked_add(self.retained_original))
            .ok_or(E::Budget)?;
        if self.compressed_payload == 0
            || sum != self.logical_total
            || sum > MAX_ARTIFACT
            || self
                .raw_native_payload
                .is_some_and(|n| n == 0 || n > MAX_ARTIFACT)
            || self.allocated.is_some_and(|a| a.measurement_basis == 0)
        {
            return Err(E::Invalid);
        }
        Ok(())
    }
}
pub struct CodecIdentity {
    pub implementation: String,
    pub version: String,
    pub settings: String,
    pub config_fingerprint: u128,
}
impl CodecIdentity {
    fn valid(&self) -> bool {
        self.config_fingerprint != 0
            && [&self.implementation, &self.version, &self.settings]
                .iter()
                .all(|s| {
                    !s.is_empty()
                        && s.len() <= 256
                        && s.bytes()
                            .all(|b| (32..=126).contains(&b) && b != b'"' && b != b'\\')
                })
    }
}
pub struct Artifact<H> {
    pub handle: H,
    pub format: Format,
    pub fence: StorageFence,
    pub sizes: Sizes,
    pub codec: CodecIdentity,
    pub arw_rle_sections: Option<u64>,
    pub origin_generation: Option<u128>,
}
pub struct RawMember {
    pub key: String,
    pub bytes: Vec<u8>,
}
pub struct RawInventory {
    pub fence: StorageFence,
    pub source_generation: u128,
    pub complete: bool,
    pub members: Vec<RawMember>,
}
fn raw_equal(
    mut a: RawInventory,
    mut b: RawInventory,
    af: StorageFence,
    bf: StorageFence,
) -> BenchResult<bool> {
    if !a.complete
        || !b.complete
        || a.fence != af
        || b.fence != bf
        || a.source_generation != af.generation
        || b.source_generation != af.generation
    {
        return Err(E::Stale);
    }
    fn sort(v: &mut [RawMember]) -> BenchResult<()> {
        if v.is_empty() || v.len() > 512 {
            return Err(E::Budget);
        }
        let mut n = 0u64;
        for m in v.iter() {
            if m.key.is_empty() || m.key.len() > 512 {
                return Err(E::Invalid);
            }
            n = n.checked_add(m.bytes.len() as u64).ok_or(E::Budget)?;
        }
        if n > MAX_RAW_COMPARE {
            return Err(E::Budget);
        }
        v.sort_by(|a, b| a.key.cmp(&b.key));
        if v.windows(2).any(|w| w[0].key == w[1].key) {
            return Err(E::Parity);
        }
        Ok(())
    }
    sort(&mut a.members)?;
    sort(&mut b.members)?;
    Ok(a.members.len() == b.members.len()
        && a.members
            .iter()
            .zip(&b.members)
            .all(|(a, b)| a.key == b.key && a.bytes == b.bytes))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheMode {
    Verify,
    WarmAfterVerification,
    FreshDecoderAfterVerification,
    ColdStorage,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadTicket {
    pub fence: StorageFence,
    pub coord: Coord,
    pub mode: CacheMode,
    pub ticket: u128,
    pub cache_witness: u128,
}
pub struct LoadResult {
    pub ticket: LoadTicket,
    pub chunk: Chunk,
    pub physical_bytes_read: Option<u64>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LodEntry {
    pub id: u128,
    pub band: u8,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LodView {
    pub pos: [i64; 3],
    pub radii_blocks: [i64; 3],
}
fn lod_reference(c: &Chunk, v: LodView) -> Vec<LodEntry> {
    let mut out = Vec::new();
    for d in &c.displays {
        let dist = d
            .pos
            .iter()
            .zip(v.pos)
            .map(|(a, b)| {
                let x = i128::from(*a) - i128::from(b);
                x * x
            })
            .sum::<i128>();
        if let Some(b) = v.radii_blocks.iter().position(|r| {
            let x = i128::from(*r) * 16;
            dist <= x * x
        }) {
            out.push(LodEntry {
                id: d.id,
                band: b as u8,
            });
        }
    }
    out.sort();
    out
}
pub struct LodResult {
    pub fence: StorageFence,
    pub coord: Coord,
    pub view: LodView,
    pub witness: u128,
    pub entries: Vec<LodEntry>,
}
pub trait NativeBench {
    type Handle;
    // Actual native zlib Anvil region/chunk/entity payload vs ARW palette/
    // RLE selection + actual zstd. Resolve logical dictionary IDs exactly.
    // Encode same fixture fields; origin available for explicit raw retention.
    // Enforce MAX_ARTIFACT before native allocation/serialization; never omit
    // arena entity records or unsupported fields just to improve compression.
    fn encode(
        &mut self,
        f: &Fixture,
        format: Format,
        origin: Option<&Artifact<Self::Handle>>,
    ) -> BenchResult<Artifact<Self::Handle>>;
    // Verify pinned immutable source/destination generation, actual codec
    // identity/options and observed sizes, not a caller-populated size model.
    fn verify_artifact(&mut self, a: &Artifact<Self::Handle>) -> BenchResult<()>;
    // Complete original native source members (region/entities/poi/external/
    // manifest/unknown as applicable), not newly regenerated NBT. Real byte
    // membership/lineage verified by adapter; None if no raw originals.
    fn raw_inventory(
        &mut self,
        a: &Artifact<Self::Handle>,
        cap: u64,
    ) -> BenchResult<Option<RawInventory>>;
    fn verify_raw_inventory(
        &mut self,
        a: &Artifact<Self::Handle>,
        r: &RawInventory,
    ) -> BenchResult<()>;
    // Prepare outside timer. ColdStorage requires independently verified
    // physical cold read state per sample (not no warmups, decoder reset,
    // or reopening FD). Must not pre-read target in prepare; None if absent.
    // FreshDecoder resets decoder only, storage/OS may be warm.
    fn prepare(
        &mut self,
        a: &Artifact<Self::Handle>,
        coord: Coord,
        mode: CacheMode,
    ) -> BenchResult<Option<LoadTicket>>;
    fn load(&mut self, a: &Artifact<Self::Handle>, t: LoadTicket) -> BenchResult<LoadResult>;
    // Actual cache/path proof, cold counters or equivalent instrumentation.
    fn verify_cache(&mut self, a: &Artifact<Self::Handle>, r: &LoadResult) -> BenchResult<bool>;
    // Actual native display-scene query on decoded/warmed scene with same
    // explicit distance policy; no terrain/file decode inside this timer. If
    // unavailable return None. No reference substitution, encode/network claim.
    fn project_lod(
        &mut self,
        a: &Artifact<Self::Handle>,
        coord: Coord,
        v: LodView,
    ) -> BenchResult<Option<LodResult>>;
}
#[derive(Clone, Copy)]
struct Sample {
    ns: u64,
    physical: Option<u64>,
}
fn timed_load<H: NativeBench>(
    h: &mut H,
    a: &Artifact<H::Handle>,
    c: &Chunk,
    mode: CacheMode,
) -> BenchResult<Option<Sample>> {
    let Some(t) = h.prepare(a, c.coord, mode)? else {
        return Ok(None);
    };
    if t.fence != a.fence
        || t.coord != c.coord
        || t.mode != mode
        || t.ticket == 0
        || t.cache_witness == 0
    {
        return Err(E::Stale);
    }
    let start = (mode != CacheMode::Verify).then(Instant::now);
    let r = h.load(a, t)?;
    let ns =
        u64::try_from(start.map_or(0, |t| t.elapsed().as_nanos())).map_err(|_| E::Measurement)?;
    black_box(&r);
    if r.ticket != t {
        return Err(E::Stale);
    }
    same(c, &r.chunk)?;
    if !h.verify_cache(a, &r)?
        || (mode == CacheMode::ColdStorage && !r.physical_bytes_read.is_some_and(|n| n > 0))
    {
        return if matches!(
            mode,
            CacheMode::ColdStorage | CacheMode::FreshDecoderAfterVerification
        ) {
            Ok(None)
        } else {
            Err(E::Measurement)
        };
    }
    // Verification outside measured load call; no SHA, sort or parity work in timer.
    Ok(Some(Sample {
        ns,
        physical: r.physical_bytes_read,
    }))
}
#[derive(Clone, Copy)]
struct Stats {
    n: usize,
    p50: f64,
    p95: f64,
    p99: f64,
    physical_bytes: Option<u64>,
}
fn stats(v: &[Sample]) -> Option<Stats> {
    if v.is_empty() {
        return None;
    }
    let mut t: Vec<_> = v.iter().map(|s| s.ns).collect();
    t.sort_unstable();
    let p = |n: usize| t[(n * t.len()).div_ceil(100).max(1) - 1] as f64 / 1000.;
    let physical_bytes = v.iter().try_fold(0u64, |a, x| a.checked_add(x.physical?));
    Some(Stats {
        n: v.len(),
        p50: p(50),
        p95: p(95),
        p99: p(99),
        physical_bytes,
    })
}
fn pair_load<H: NativeBench>(
    h: &mut H,
    f: &Fixture,
    a: &Artifact<H::Handle>,
    b: &Artifact<H::Handle>,
    mode: CacheMode,
    repeats: usize,
    r: &mut Rng,
) -> BenchResult<Option<[Stats; 2]>> {
    let mut result = [Vec::new(), Vec::new()];
    for _ in 0..repeats {
        let mut order: Vec<_> = (0..f.chunks.len()).collect();
        r.shuffle(&mut order);
        for j in order {
            let mut pair = [(0, a), (1, b)];
            r.shuffle(&mut pair);
            for (i, artifact) in pair {
                let Some(s) = timed_load(h, artifact, &f.chunks[j], mode)? else {
                    return Ok(None);
                };
                result[i].push(s);
            }
        }
    }
    Ok(Some([
        stats(&result[0]).ok_or(E::Measurement)?,
        stats(&result[1]).ok_or(E::Measurement)?,
    ]))
}
fn pair_lod<H: NativeBench>(
    h: &mut H,
    f: &Fixture,
    a: &Artifact<H::Handle>,
    b: &Artifact<H::Handle>,
    repeats: usize,
    r: &mut Rng,
) -> BenchResult<Option<[Stats; 2]>> {
    if f.scenario != Scenario::DisplayArena {
        return Ok(None);
    }
    let mut samples = [Vec::new(), Vec::new()];
    for _ in 0..repeats {
        let mut order: Vec<_> = (0..f.chunks.len()).collect();
        r.shuffle(&mut order);
        for j in order {
            let c = &f.chunks[j];
            let v = LodView {
                pos: [
                    i64::from(c.coord.x) * 256 + 128,
                    68 * 16,
                    i64::from(c.coord.z) * 256 + 128,
                ],
                radii_blocks: [4, 8, 12],
            };
            let want = lod_reference(c, v);
            let mut pair = [(0, a), (1, b)];
            r.shuffle(&mut pair);
            for (i, artifact) in pair {
                let t = Instant::now();
                let got = h.project_lod(artifact, c.coord, v)?;
                let ns = u64::try_from(t.elapsed().as_nanos()).map_err(|_| E::Measurement)?;
                let Some(mut got) = got else {
                    return Ok(None);
                };
                black_box(&got);
                if got.fence != artifact.fence
                    || got.coord != c.coord
                    || got.view != v
                    || got.witness == 0
                    || got.entries.len() > DISPLAYS
                {
                    return Err(E::Stale);
                }
                got.entries.sort();
                if got.entries != want {
                    return Err(E::Parity);
                }
                samples[i].push(Sample { ns, physical: None });
            }
        }
    }
    Ok(Some([
        stats(&samples[0]).ok_or(E::Measurement)?,
        stats(&samples[1]).ok_or(E::Measurement)?,
    ]))
}
fn opt_u(v: Option<u64>) -> String {
    v.map(|x| x.to_string()).unwrap_or("null".into())
}
fn ratio(a: u64, b: u64) -> String {
    if b == 0 {
        "null".into()
    } else {
        format!("{:.9}", a as f64 / b as f64)
    }
}
fn hex(b: &[u8]) -> String {
    let mut s = String::new();
    for x in b {
        let _ = write!(s, "{x:02x}");
    }
    s
}
fn sizes_json(s: Sizes) -> String {
    format!(
        r#"{{"raw_native_payload":{},"compressed_payload":{},"metadata":{},"wal":{},"retained_original":{},"logical_total":{},"allocated":{},"payload_ratio_to_raw":{}}}"#,
        opt_u(s.raw_native_payload),
        s.compressed_payload,
        s.index_metadata,
        s.wal,
        s.retained_original,
        s.logical_total,
        opt_u(s.allocated.map(|a| a.bytes)),
        s.raw_native_payload
            .map(|x| ratio(s.compressed_payload, x))
            .unwrap_or("null".into())
    )
}
fn codec_json(c: &CodecIdentity) -> String {
    format!(
        r#"{{"implementation":"{}","version":"{}","settings":"{}","config_fingerprint":"{:032x}"}}"#,
        c.implementation, c.version, c.settings, c.config_fingerprint
    )
}
fn stats_json(s: Stats) -> String {
    format!(
        r#"{{"n":{},"p50_us":{:.6},"p95_us":{:.6},"p99_us":{:.6},"physical_bytes_read_total":{}}}"#,
        s.n,
        s.p50,
        s.p95,
        s.p99,
        opt_u(s.physical_bytes)
    )
}
fn pair_json(p: Option<[Stats; 2]>) -> String {
    p.map(|[a, b]| format!(r#"{{"anvil":{},"arw":{}}}"#, stats_json(a), stats_json(b)))
        .unwrap_or("null".into())
}
fn scenario<H: NativeBench>(h: &mut H, s: Scenario, c: Config) -> BenchResult<String> {
    let f = generate(s, c)?;
    let (d, raw) = fixture_digest(&f)?;
    let a = h.encode(&f, Format::AnvilZlib, None)?;
    let b = h.encode(&f, Format::ArwPaletteZstd, Some(&a))?;
    for (x, fmt) in [(&a, Format::AnvilZlib), (&b, Format::ArwPaletteZstd)] {
        if x.format != fmt
            || x.fence.generation == 0
            || x.fence.registry_epoch == 0
            || x.fence.fixture != d
            || !x.codec.valid()
        {
            return Err(E::Stale);
        }
        x.sizes.validate()?;
        h.verify_artifact(x)?;
    }
    if a.fence.generation == b.fence.generation
        || a.fence.registry_epoch != b.fence.registry_epoch
        || b.origin_generation != Some(a.fence.generation)
    {
        return Err(E::Stale);
    }
    // Both full normalized readbacks BEFORE timing. Any later "fresh decoder"
    // is post-verification, never a true cold storage/OS cache claim.
    for chunk in &f.chunks {
        for x in [&a, &b] {
            timed_load(h, x, chunk, CacheMode::Verify)?.ok_or(E::MissingAdapter)?;
        }
    }
    let raw_exact = match (
        h.raw_inventory(&a, MAX_RAW_COMPARE)?,
        h.raw_inventory(&b, MAX_RAW_COMPARE)?,
    ) {
        (Some(x), Some(y)) => {
            h.verify_raw_inventory(&a, &x)?;
            h.verify_raw_inventory(&b, &y)?;
            Some(raw_equal(x, y, a.fence, b.fence)?)
        }
        _ => None,
    };
    let mut r = Rng(c.seed ^ (s.base().0 as i64 as u64));
    if c.warmups > 0 {
        pair_load(
            h,
            &f,
            &a,
            &b,
            CacheMode::WarmAfterVerification,
            c.warmups,
            &mut r,
        )?
        .ok_or(E::MissingAdapter)?;
    }
    let warm = pair_load(
        h,
        &f,
        &a,
        &b,
        CacheMode::WarmAfterVerification,
        c.repeats,
        &mut r,
    )?
    .ok_or(E::MissingAdapter)?;
    let lod = pair_lod(h, &f, &a, &b, c.repeats, &mut r)?;
    let fresh = pair_load(
        h,
        &f,
        &a,
        &b,
        CacheMode::FreshDecoderAfterVerification,
        c.repeats,
        &mut r,
    )?;
    let cold = pair_load(h, &f, &a, &b, CacheMode::ColdStorage, c.repeats, &mut r)?;
    let alloc = match (a.sizes.allocated, b.sizes.allocated) {
        (Some(x), Some(y)) if x.measurement_basis == y.measurement_basis => ratio(y.bytes, x.bytes),
        _ => "null".into(),
    };
    Ok(format!(
        r#"{{"scenario":"{}","seed":{},"chunks":{},"normalized_fixture_bytes":{},"normalized_sha256":"{}","fnv1a64":"{:016x}","normalized_verified":true,"byte_exact_originals":{},"anvil_codec":{},"arw_codec":{},"anvil_sizes":{},"arw_sizes":{},"arw_rle_sections":{},"arw_over_anvil_payload_ratio":{},"arw_over_anvil_full_logical_ratio":{},"arw_over_anvil_allocated_ratio":{},"warm_after_verification":{},"fresh_decoder_after_verification_not_cold_io":{},"verified_cold_storage":{},"display_lod_after_warm":{}}}"#,
        s.name(),
        c.seed,
        c.chunks,
        raw,
        hex(&d.sha256),
        d.fnv1a64,
        raw_exact.map(|v| v.to_string()).unwrap_or("null".into()),
        codec_json(&a.codec),
        codec_json(&b.codec),
        sizes_json(a.sizes),
        sizes_json(b.sizes),
        opt_u(b.arw_rle_sections),
        ratio(b.sizes.compressed_payload, a.sizes.compressed_payload),
        ratio(b.sizes.logical_total, a.sizes.logical_total),
        alloc,
        pair_json(Some(warm)),
        pair_json(fresh),
        pair_json(cold),
        pair_json(lod)
    ))
}
pub fn run<H: NativeBench>(h: &mut H, c: Config) -> BenchResult<String> {
    if !c.valid() {
        return Err(E::Budget);
    }
    let mut rows = Vec::new();
    for s in [
        Scenario::Overworld,
        Scenario::SkyLobby,
        Scenario::DisplayArena,
    ] {
        rows.push(scenario(h, s, c)?);
    }
    Ok(format!(
        r#"{{"status":"MEASURED_SYNTHETIC_ONLY","cache_note":"verified cold only with native evidence; null means unavailable","scenarios":[{}]}}"#,
        rows.join(",")
    ))
}
fn main() {
    println!(
        r#"{{"status":"BLOCKED","reason":"bind actual native Anvil zlib and ARW palette/RLE+zstd adapter to run(); no measurements","scenarios":null}}"#
    );
    std::process::exit(2);
}

// SHA-256 for canonical fixture parity, not a security/authentication API.
// Std-only fixed-size block implementation, independently test against
// published empty/abc vectors. No dependency or fake FNV-as-SHA digest.
fn sha256(input: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h = [
        0x6a09e667u32,
        0xbb67ae85,
        0x3c6ef372,
        0xa54ff53a,
        0x510e527f,
        0x9b05688c,
        0x1f83d9ab,
        0x5be0cd19,
    ];
    fn block(h: &mut [u32; 8], x: &[u8; 64], k: &[u32; 64]) {
        let mut w = [0u32; 64];
        for (word, bytes) in w[..16].iter_mut().zip(x.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..64 {
            let a = w[i - 15];
            let b = w[i - 2];
            let s0 = a.rotate_right(7) ^ a.rotate_right(18) ^ (a >> 3);
            let s1 = b.rotate_right(17) ^ b.rotate_right(19) ^ (b >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut z] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = z
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            z = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (i, x) in [a, b, c, d, e, f, g, z].into_iter().enumerate() {
            h[i] = h[i].wrapping_add(x);
        }
    }
    let (blocks, r) = input.as_chunks::<64>();
    for x in blocks {
        block(&mut h, x, &K);
    }
    let mut tail = [0u8; 128];
    tail[..r.len()].copy_from_slice(r);
    tail[r.len()] = 0x80;
    let end = if r.len() < 56 { 64 } else { 128 };
    tail[end - 8..end].copy_from_slice(&(input.len() as u64).wrapping_mul(8).to_be_bytes());
    for x in tail[..end].as_chunks::<64>().0 {
        block(&mut h, x, &K);
    }
    let mut out = [0; 32];
    for (i, x) in h.into_iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn sha_and_fnv_vectors() {
        use super::*;
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(digest(b"hello").fnv1a64, 0xa430d84680aabd0b);
    }
    #[test]
    fn fixture_determinism() {
        use super::*;
        let cfg = Config {
            seed: 123,
            chunks: 1,
            repeats: 1,
            warmups: 0,
        };
        let a = generate(Scenario::Overworld, cfg).unwrap();
        let b = generate(Scenario::Overworld, cfg).unwrap();
        assert_eq!(fixture_digest(&a), fixture_digest(&b));
        let mut c = cfg;
        c.seed += 1;
        assert_ne!(
            fixture_digest(&a),
            fixture_digest(&generate(Scenario::Overworld, c).unwrap())
        );
    }
    #[test]
    fn sky_sparse() {
        use super::*;
        let f = generate(
            Scenario::SkyLobby,
            Config {
                seed: 123,
                chunks: 1,
                repeats: 1,
                warmups: 0,
            },
        )
        .unwrap();
        let x = &f.chunks[0];
        let air = x
            .sections
            .iter()
            .flat_map(|s| &s.states)
            .filter(|&&x| x == 0)
            .count();
        assert!(air > SECTIONS * CELLS * 95 / 100);
    }
    #[test]
    fn arena_500_mixed() {
        use super::*;
        let c = Config {
            seed: 123,
            chunks: 2,
            repeats: 1,
            warmups: 0,
        };
        let f = generate(Scenario::DisplayArena, c).unwrap();
        let mut ids = BTreeSet::new();
        for x in f.chunks {
            assert_eq!(x.displays.len(), 500);
            assert_eq!(
                x.displays
                    .iter()
                    .filter(|d| matches!(&d.payload, DisplayPayload::Block(_)))
                    .count(),
                250
            );
            for d in x.displays {
                assert!(ids.insert(d.id));
            }
        }
    }
    #[test]
    fn block_change_rejected() {
        use super::*;
        let f = generate(
            Scenario::Overworld,
            Config {
                seed: 123,
                chunks: 1,
                repeats: 1,
                warmups: 0,
            },
        )
        .unwrap();
        let a = &f.chunks[0];
        let mut b = a.clone();
        b.sections[0].states[0] = (b.sections[0].states[0] + 1) % STATES.len() as u8;
        assert_eq!(same(a, &b), Err(E::Parity));
    }
    #[test]
    fn canonical_display_order_but_not_lost_data() {
        use super::*;
        let f = generate(
            Scenario::DisplayArena,
            Config {
                seed: 123,
                chunks: 1,
                repeats: 1,
                warmups: 0,
            },
        )
        .unwrap();
        let a = &f.chunks[0];
        let mut b = a.clone();
        b.displays.reverse();
        assert_eq!(same(a, &b), Ok(()));
        b.displays.pop();
        assert_eq!(same(a, &b), Err(E::Parity));
    }
    #[test]
    fn raw_exact_not_normalized() {
        use super::*;
        let fence = |g: u128| StorageFence {
            generation: g,
            revision: 1,
            registry_epoch: 1,
            fixture: digest(b"fixture"),
        };
        let raw = |f: StorageFence, bytes: &[u8]| RawInventory {
            fence: f,
            source_generation: 1,
            complete: true,
            members: vec![RawMember {
                key: "region-fixture".into(),
                bytes: bytes.to_vec(),
            }],
        };
        assert_eq!(
            raw_equal(raw(fence(1), b"a"), raw(fence(2), b"a"), fence(1), fence(2)),
            Ok(true)
        );
        assert_eq!(
            raw_equal(raw(fence(1), b"a"), raw(fence(2), b"b"), fence(1), fence(2)),
            Ok(false)
        );
    }
    #[test]
    fn distinct_size_bases() {
        use super::*;
        let mut s = Sizes {
            raw_native_payload: Some(100),
            compressed_payload: 20,
            index_metadata: 3,
            wal: 2,
            retained_original: 10,
            logical_total: 35,
            allocated: None,
        };
        assert_eq!(s.validate(), Ok(()));
        s.logical_total = 20;
        assert_eq!(s.validate(), Err(E::Invalid));
    }
    #[test]
    fn percentile_and_optional_physical() {
        use super::*;
        let v = [
            Sample {
                ns: 9000,
                physical: Some(1),
            },
            Sample {
                ns: 1000,
                physical: None,
            },
            Sample {
                ns: 5000,
                physical: Some(3),
            },
        ];
        let p = stats(&v).unwrap();
        assert_eq!((p.p50, p.p95, p.p99), (5., 9., 9.));
        assert_eq!(p.physical_bytes, None);
        assert!(stats(&[]).is_none());
    }
    #[test]
    fn paired_order_deterministic() {
        use super::*;
        let mut r = Rng(9);
        let mut s = Rng(9);
        let mut a = [0, 1, 2, 3];
        let mut b = a;
        r.shuffle(&mut a);
        s.shuffle(&mut b);
        assert_eq!(a, b);
        a.sort();
        assert_eq!(a, [0, 1, 2, 3]);
    }
    #[test]
    fn lod_boundaries() {
        use super::*;
        let c = Chunk {
            coord: Coord { x: 0, z: 0 },
            sections: vec![],
            displays: [16, 32, 48, 64]
                .into_iter()
                .enumerate()
                .map(|(i, x)| Display {
                    id: i as u128 + 1,
                    pos: [x, 0, 0],
                    scale: [256; 3],
                    payload: DisplayPayload::Block(7),
                })
                .collect(),
        };
        let p = lod_reference(
            &c,
            LodView {
                pos: [0; 3],
                radii_blocks: [1, 2, 3],
            },
        );
        assert_eq!(
            p,
            vec![
                LodEntry { id: 1, band: 0 },
                LodEntry { id: 2, band: 1 },
                LodEntry { id: 3, band: 2 }
            ]
        );
    }
    #[test]
    fn bounded_config() {
        use super::*;
        let c = Config {
            seed: 123,
            chunks: MAX_CHUNKS + 1,
            repeats: 1,
            warmups: 0,
        };
        assert!(matches!(generate(Scenario::Overworld, c), Err(E::Budget)));
    }
}
