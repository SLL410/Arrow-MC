#![forbid(unsafe_code)]
//! ARW section payloads, independent of outer compression/dictionary.
//! World-global IDs are opaque u32 values; checked decode validates the caller
//! provided dictionary bound. No implicit air normalization or lossy conversion.
use crate::types::{BIOME_SECTION_VOLUME, SECTION_VOLUME, section_block_index};
use thiserror::Error;

const MAX_SECTION_BYTES: usize = 65536;
const MAX_BIOME_BYTES: usize = 1024;
const SIDE: usize = 16;
const LAYER: usize = 256;
const MAX_SPARSE: usize = 256;
const SPARSE_EARLY_EXIT: usize = 64;
const MAX_DIRECT_PALETTE: usize = 256;
type Result<T> = std::result::Result<T, SectionCodecError>;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SectionCodecError {
    #[error("truncated section")]
    Truncated,
    #[error("trailing section bytes")]
    Trailing,
    #[error("unknown section mode {0}")]
    UnknownSectionMode(u8),
    #[error("unknown biome mode {0}")]
    UnknownBiomeMode(u8),
    #[error("mode {0:?} not applicable")]
    NotApplicable(SectionMode),
    #[error("u32 LEB128 overflow")]
    VarintOverflow,
    #[error("noncanonical u32 LEB128")]
    NonCanonicalVarint,
    #[error("section length or count exceeds bound")]
    Limit,
    #[error("invalid palette (length/order/unused entry)")]
    Palette,
    #[error("local palette index outside range")]
    Index,
    #[error("invalid sparse position or dominant value")]
    Sparse,
    #[error("invalid run length, adjacency or total")]
    Run,
    #[error("invalid Y diff mask or redundant diff")]
    Mask,
    #[error("invalid bit width or value")]
    Bits,
    #[error("nonzero bit padding")]
    Padding,
    #[error("invalid column height or unused index")]
    Column,
}
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionMode {
    Uniform = 0,
    YLayerUniform = 1,
    SparseDiff = 2,
    YSliceXorBitpacked = 3,
    Morton3DRle = 4,
    ColumnHeightExtrusion = 5,
    DirectBitpacked = 6,
}
impl SectionMode {
    fn parse(tag: u8) -> Result<Self> {
        match tag {
            0 => Ok(Self::Uniform),
            1 => Ok(Self::YLayerUniform),
            2 => Ok(Self::SparseDiff),
            3 => Ok(Self::YSliceXorBitpacked),
            4 => Ok(Self::Morton3DRle),
            5 => Ok(Self::ColumnHeightExtrusion),
            6 => Ok(Self::DirectBitpacked),
            _ => Err(SectionCodecError::UnknownSectionMode(tag)),
        }
    }
}
/// Uniform sections do not need a materialized 4096-element block array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedSectionCompact {
    Uniform(u32),
    Dense(Box<[u32; SECTION_VOLUME]>),
}
fn take<'a>(src: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    if src.len() < n {
        return Err(SectionCodecError::Truncated);
    }
    let (a, b) = src.split_at(n);
    *src = b;
    Ok(a)
}
fn byte(src: &mut &[u8]) -> Result<u8> {
    Ok(take(src, 1)?[0])
}
fn end(src: &[u8]) -> Result<()> {
    if src.is_empty() {
        Ok(())
    } else {
        Err(SectionCodecError::Trailing)
    }
}

/// Canonical unsigned LEB128, no signed Minecraft VarInt interpretation.
pub(crate) fn write_var_u32(out: &mut Vec<u8>, mut x: u32) {
    while x >= 128 {
        out.push(((x & 127) as u8) | 128);
        x >>= 7;
    }
    out.push(x as u8);
}
pub(crate) fn read_var_u32(src: &mut &[u8]) -> Result<u32> {
    let mut x = 0u32;
    for i in 0..5 {
        let b = byte(src)?;
        if i == 4 && b & 0xf0 != 0 {
            return Err(SectionCodecError::VarintOverflow);
        }
        x |= u32::from(b & 127) << (i * 7);
        if b & 128 == 0 {
            if i > 0 && b == 0 {
                return Err(SectionCodecError::NonCanonicalVarint);
            }
            return Ok(x);
        }
    }
    Err(SectionCodecError::VarintOverflow)
}
pub fn write_var_usize(out: &mut Vec<u8>, x: usize) -> Result<()> {
    write_var_u32(
        out,
        u32::try_from(x).map_err(|_| SectionCodecError::VarintOverflow)?,
    );
    Ok(())
}
pub(crate) fn read_var_usize(src: &mut &[u8]) -> Result<usize> {
    usize::try_from(read_var_u32(src)?).map_err(|_| SectionCodecError::VarintOverflow)
}
fn bounded_count(src: &mut &[u8], max: usize) -> Result<usize> {
    let n = read_var_usize(src)?;
    if n > max {
        Err(SectionCodecError::Limit)
    } else {
        Ok(n)
    }
}

/// Continuous little-endian bitstream: lower bits of each value first, then
/// lower bits of each byte first. Final unused high bits are zero.
#[derive(Default)]
pub(crate) struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    held: u8,
}
impl BitWriter {
    pub(crate) fn new() -> Self {
        Self::default()
    }
    pub(crate) fn write(&mut self, v: u32, width: u8) -> Result<()> {
        if !(1..=32).contains(&width) || (width < 32 && v >> width != 0) {
            return Err(SectionCodecError::Bits);
        }
        self.acc |= u64::from(v) << self.held;
        self.held += width; // previous held < 8, width <= 32
        while self.held >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.held -= 8;
        }
        Ok(())
    }
    pub(crate) fn finish(mut self) -> Vec<u8> {
        if self.held != 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}
pub(crate) struct BitReader<'a> {
    src: &'a [u8],
    acc: u64,
    held: u8,
}
impl<'a> BitReader<'a> {
    pub(crate) fn new(src: &'a [u8]) -> Self {
        Self {
            src,
            acc: 0,
            held: 0,
        }
    }
    pub(crate) fn read(&mut self, width: u8) -> Result<u32> {
        if !(1..=32).contains(&width) {
            return Err(SectionCodecError::Bits);
        }
        while self.held < width {
            let b = byte(&mut self.src)?;
            self.acc |= u64::from(b) << self.held;
            self.held += 8;
        }
        let mask = (1u64 << width) - 1;
        let v = (self.acc & mask) as u32;
        self.acc >>= width;
        self.held -= width;
        Ok(v)
    }
    pub(crate) fn finish(self) -> Result<()> {
        end(self.src)?;
        if self.acc != 0 {
            Err(SectionCodecError::Padding)
        } else {
            Ok(())
        }
    }
}
fn width_for(n: usize) -> u8 {
    ((usize::BITS - (n.saturating_sub(1)).leading_zeros()) as u8).max(1)
}
fn packed_len(count: usize, width: usize) -> Result<usize> {
    count
        .checked_mul(width)
        .and_then(|v| v.checked_add(7))
        .map(|v| v / 8)
        .ok_or(SectionCodecError::Limit)
}
fn pack_into(out: &mut Vec<u8>, values: impl IntoIterator<Item = u32>, width: u8) -> Result<()> {
    let mut b = BitWriter::new();
    for v in values {
        b.write(v, width)?;
    }
    out.extend_from_slice(&b.finish());
    Ok(())
}
fn unpack_into(src: &mut &[u8], output: &mut [u32], width: u8) -> Result<()> {
    let len = packed_len(output.len(), width as usize)?;
    let mut b = BitReader::new(take(src, len)?);
    for v in output {
        *v = b.read(width)?;
    }
    b.finish()
}

/// Valid domain x,y,z < 16; lower four bits are interleaved x,y,z.
pub const fn morton3d_encode(x: usize, y: usize, z: usize) -> usize {
    let mut i = 0;
    let mut c = 0;
    while i < 4 {
        c |= ((x >> i) & 1) << (3 * i);
        c |= ((y >> i) & 1) << (3 * i + 1);
        c |= ((z >> i) & 1) << (3 * i + 2);
        i += 1;
    }
    c
}
/// Valid domain code < 4096; extracts the 12 Morton bits.
pub const fn morton3d_decode(code: usize) -> (usize, usize, usize) {
    let mut i = 0;
    let (mut x, mut y, mut z) = (0, 0, 0);
    while i < 4 {
        x |= ((code >> (3 * i)) & 1) << i;
        y |= ((code >> (3 * i + 1)) & 1) << i;
        z |= ((code >> (3 * i + 2)) & 1) << i;
        i += 1;
    }
    (x, y, z)
}
fn morton_linear(code: usize) -> usize {
    let (x, y, z) = morton3d_decode(code);
    section_block_index(x, y, z)
}
fn linear(i: usize) -> usize {
    i
}

struct Palette<const N: usize> {
    ids: Vec<u32>,
    local: [u32; N],
}
fn palette<const N: usize>(values: &[u32; N]) -> Palette<N> {
    // Fixed typed volume. Sort (global ID, position), then assign monotonically;
    // no hash order, failed lookup, or guessed/default local ID.
    let mut order: Vec<(u32, usize)> = values
        .iter()
        .copied()
        .enumerate()
        .map(|(i, v)| (v, i))
        .collect();
    order.sort_unstable();
    let mut ids = Vec::new();
    let mut local = [0u32; N];
    for (v, i) in order {
        if ids.last() != Some(&v) {
            ids.push(v);
        }
        local[i] = (ids.len() - 1) as u32; // N <= 4096 at internal call sites
    }
    Palette { ids, local }
}
fn header(tag: u8, ids: &[u32]) -> Vec<u8> {
    let mut out = vec![tag];
    write_var_u32(&mut out, ids.len() as u32);
    for &id in ids {
        write_var_u32(&mut out, id);
    }
    out
}
fn read_global_id(src: &mut &[u8], max_global_id_exclusive: Option<u32>) -> Result<u32> {
    let id = read_var_u32(src)?;
    if max_global_id_exclusive.is_some_and(|max| id >= max) {
        return Err(SectionCodecError::Palette);
    }
    Ok(id)
}
fn read_palette(
    src: &mut &[u8],
    max: usize,
    max_global_id_exclusive: Option<u32>,
) -> Result<Vec<u32>> {
    let n = bounded_count(src, max)?;
    if n == 0 {
        return Err(SectionCodecError::Palette);
    }
    // At least one byte per entry; avoid allocating for a truncated input.
    if src.len() < n {
        return Err(SectionCodecError::Truncated);
    }
    let mut p = Vec::with_capacity(n);
    for _ in 0..n {
        let v = read_global_id(src, max_global_id_exclusive)?;
        if p.last().is_some_and(|&last| last >= v) {
            return Err(SectionCodecError::Palette);
        }
        p.push(v);
    }
    Ok(p)
}
fn check_index(v: u32, n: usize) -> Result<usize> {
    let i = usize::try_from(v).map_err(|_| SectionCodecError::Index)?;
    if i < n {
        Ok(i)
    } else {
        Err(SectionCodecError::Index)
    }
}
fn materialize<const N: usize>(ids: &[u32], local: [u32; N]) -> Result<[u32; N]> {
    let mut used = vec![false; ids.len()];
    let mut out = [0; N];
    for (i, v) in local.into_iter().enumerate() {
        let j = check_index(v, ids.len())?;
        used[j] = true;
        out[i] = ids[j];
    }
    if used.contains(&false) {
        return Err(SectionCodecError::Palette);
    }
    Ok(out)
}

fn uniform<const N: usize>(values: &[u32; N]) -> Option<Vec<u8>> {
    let &first = values.first()?;
    if !values.iter().all(|&x| x == first) {
        return None;
    }
    let mut out = vec![0];
    write_var_u32(&mut out, first);
    Some(out)
}
fn layer_uniform(blocks: &[u32; SECTION_VOLUME]) -> Option<Vec<u8>> {
    let mut out = vec![SectionMode::YLayerUniform as u8];
    for slice in blocks.as_chunks::<LAYER>().0 {
        let id = slice[0];
        if slice.iter().any(|&v| v != id) {
            return None;
        }
        write_var_u32(&mut out, id);
    }
    Some(out)
}
fn sparse(blocks: &[u32; SECTION_VOLUME], p: &Palette<SECTION_VOLUME>) -> Option<(usize, Vec<u8>)> {
    let mut counts = vec![0usize; p.ids.len()];
    for &i in &p.local {
        counts[i as usize] += 1;
    }
    let mut best = 0;
    for i in 1..counts.len() {
        if counts[i] > counts[best] {
            best = i;
        }
    } // lower ID wins ties
    let n = SECTION_VOLUME - counts[best];
    if n > MAX_SPARSE {
        return None;
    }
    let dominant = p.ids[best];
    let mut out = vec![SectionMode::SparseDiff as u8];
    write_var_u32(&mut out, dominant);
    write_var_u32(&mut out, n as u32);
    let mut next = 0;
    for (i, &v) in blocks.iter().enumerate() {
        if v != dominant {
            write_var_u32(&mut out, (i - next) as u32);
            write_var_u32(&mut out, v);
            next = i + 1;
        }
    }
    Some((n, out))
}
fn direct_bitpacked(p: &Palette<SECTION_VOLUME>) -> Result<Vec<u8>> {
    if !(2..=MAX_DIRECT_PALETTE).contains(&p.ids.len()) {
        return Err(SectionCodecError::NotApplicable(
            SectionMode::DirectBitpacked,
        ));
    }
    let mut out = header(SectionMode::DirectBitpacked as u8, &p.ids);
    pack_into(&mut out, p.local.iter().copied(), width_for(p.ids.len()))?;
    Ok(out)
}
fn slice_xor(p: &Palette<SECTION_VOLUME>) -> Result<Vec<u8>> {
    let mut out = header(SectionMode::YSliceXorBitpacked as u8, &p.ids);
    let b = width_for(p.ids.len());
    pack_into(&mut out, p.local[..LAYER].iter().copied(), b)?;
    let mut mask = 0u16;
    for y in 1..SIDE {
        let i = y * LAYER;
        if p.local[i..i + LAYER] != p.local[i - LAYER..i] {
            mask |= 1u16 << (y - 1);
        }
    }
    out.extend_from_slice(&mask.to_le_bytes());
    for y in 1..SIDE {
        if mask & (1u16 << (y - 1)) != 0 {
            let i = y * LAYER;
            pack_into(
                &mut out,
                p.local[i..i + LAYER]
                    .iter()
                    .zip(&p.local[i - LAYER..i])
                    .map(|(&a, &b)| a ^ b),
                b,
            )?;
        }
    }
    Ok(out)
}
fn rle<const N: usize>(tag: u8, p: &Palette<N>, index: fn(usize) -> usize) -> Vec<u8> {
    let mut runs: Vec<(u32, u32)> = Vec::new(); // (len, local ID)
    for pos in 0..N {
        let i = p.local[index(pos)];
        if let Some((n, last)) = runs.last_mut()
            && *last == i
        {
            *n += 1;
            continue;
        }
        runs.push((1, i));
    }
    let mut out = header(tag, &p.ids);
    write_var_u32(&mut out, runs.len() as u32);
    for (n, id) in runs {
        write_var_u32(&mut out, n - 1);
        write_var_u32(&mut out, id);
    }
    out
}

// Each column record h (5 bits), fill, surface, above (b bits each).
// Order z=0..15 outer, x=0..15 inner. At h=16 all fill; h=0
// no fill; h=15 no above. Unused indices are canonical zero.
#[derive(Clone, Copy)]
struct Column {
    h: u8,
    fill: u32,
    surface: u32,
    above: u32,
}
impl Column {
    fn at(self, y: usize) -> u32 {
        if y < self.h as usize {
            self.fill
        } else if y == self.h as usize {
            self.surface
        } else {
            self.above
        }
    }
    fn validate(self, plen: usize) -> Result<()> {
        if self.h > 16
            || (self.h == 0 && self.fill != 0)
            || (self.h >= 15 && self.above != 0)
            || (self.h == 16 && self.surface != 0)
        {
            return Err(SectionCodecError::Column);
        }
        check_index(self.fill, plen)?;
        check_index(self.surface, plen)?;
        check_index(self.above, plen)?;
        Ok(())
    }
}
fn column_of(p: &Palette<SECTION_VOLUME>, x: usize, z: usize) -> Option<Column> {
    let at = |y| p.local[section_block_index(x, y, z)];
    let fill = at(0);
    let h = (1..SIDE).find(|&y| at(y) != fill).unwrap_or(SIDE);
    let c = if h == SIDE {
        Column {
            h: 16,
            fill,
            surface: 0,
            above: 0,
        }
    } else if h == 1 && (1..SIDE).all(|y| at(y) == at(1)) {
        Column {
            h: 0,
            fill: 0,
            surface: fill,
            above: at(1),
        }
    } else {
        Column {
            h: h as u8,
            fill,
            surface: at(h),
            above: if h + 1 < SIDE { at(h + 1) } else { 0 },
        }
    };
    // Exact representability, not an assumed terrain monotonicity predicate.
    (0..SIDE).all(|y| c.at(y) == at(y)).then_some(c)
}
fn columns(p: &Palette<SECTION_VOLUME>) -> Result<Vec<u8>> {
    let mut out = header(SectionMode::ColumnHeightExtrusion as u8, &p.ids);
    let width = width_for(p.ids.len());
    let mut bw = BitWriter::new();
    for z in 0..SIDE {
        for x in 0..SIDE {
            let c = column_of(p, x, z).ok_or(SectionCodecError::NotApplicable(
                SectionMode::ColumnHeightExtrusion,
            ))?;
            c.validate(p.ids.len())?;
            bw.write(u32::from(c.h), 5)?;
            bw.write(c.fill, width)?;
            bw.write(c.surface, width)?;
            bw.write(c.above, width)?;
        }
    }
    out.extend_from_slice(&bw.finish());
    Ok(out)
}

pub fn encode_section_with_mode(
    blocks: &[u32; SECTION_VOLUME],
    mode: SectionMode,
) -> Result<Vec<u8>> {
    let unavailable = || SectionCodecError::NotApplicable(mode);
    match mode {
        SectionMode::Uniform => uniform(blocks).ok_or_else(unavailable),
        SectionMode::YLayerUniform => layer_uniform(blocks).ok_or_else(unavailable),
        SectionMode::SparseDiff => sparse(blocks, &palette(blocks))
            .map(|(_, bytes)| bytes)
            .ok_or_else(unavailable),
        SectionMode::YSliceXorBitpacked => slice_xor(&palette(blocks)),
        SectionMode::Morton3DRle => Ok(rle(mode as u8, &palette(blocks), morton_linear)),
        SectionMode::ColumnHeightExtrusion => columns(&palette(blocks)),
        SectionMode::DirectBitpacked => direct_bitpacked(&palette(blocks)),
    }
}
fn prefer(best: &mut Vec<u8>, candidate: Vec<u8>) {
    // Internally emitted candidates always have a tag, compare it on exact tie.
    if candidate.len() < best.len()
        || (candidate.len() == best.len() && candidate.first() < best.first())
    {
        *best = candidate;
    }
}
pub fn encode_section_best(blocks: &[u32; SECTION_VOLUME]) -> Vec<u8> {
    // Common uniform and layered sections never build/sort a local palette.
    if let Some(v) = uniform(blocks) {
        return v;
    }
    if let Some(v) = layer_uniform(blocks) {
        return v;
    }
    let p = palette(blocks);
    let sparse_candidate = match sparse(blocks, &p) {
        Some((n, mut best)) if n <= SPARSE_EARLY_EXIT => {
            if let Ok(v) = direct_bitpacked(&p) {
                prefer(&mut best, v);
            }
            return best;
        }
        candidate => candidate,
    };
    // RLE is a total encoding for every fixed-size section (even all distinct),
    // avoiding unwrap/expect or an invalid empty fallback in this infallible API.
    let mut best = rle(SectionMode::Morton3DRle as u8, &p, morton_linear);
    if let Some((_, v)) = sparse_candidate {
        prefer(&mut best, v);
    }
    if let Ok(v) = slice_xor(&p) {
        prefer(&mut best, v);
    }
    if let Ok(v) = columns(&p) {
        prefer(&mut best, v);
    }
    if let Ok(v) = direct_bitpacked(&p) {
        prefer(&mut best, v);
    }
    best
}
/// Cheap validated tag query, not a validation of the rest of the payload.
/// Call decode_section to establish integrity and canonical payload constraints.
pub fn inspect_section_mode(bytes: &[u8]) -> Result<SectionMode> {
    if bytes.len() > MAX_SECTION_BYTES {
        return Err(SectionCodecError::Limit);
    }
    SectionMode::parse(*bytes.first().ok_or(SectionCodecError::Truncated)?)
}

fn read_sparse(
    src: &mut &[u8],
    max_global_id_exclusive: Option<u32>,
) -> Result<[u32; SECTION_VOLUME]> {
    let dom = read_global_id(src, max_global_id_exclusive)?;
    let n = bounded_count(src, MAX_SPARSE)?;
    let mut out = [dom; SECTION_VOLUME];
    let mut next = 0usize;
    for _ in 0..n {
        let delta = read_var_usize(src)?;
        let pos = next.checked_add(delta).ok_or(SectionCodecError::Sparse)?;
        if pos >= SECTION_VOLUME {
            return Err(SectionCodecError::Sparse);
        }
        let id = read_global_id(src, max_global_id_exclusive)?;
        if id == dom {
            return Err(SectionCodecError::Sparse);
        }
        out[pos] = id;
        next = pos + 1;
    }
    Ok(out)
}
fn read_slice(
    src: &mut &[u8],
    max_global_id_exclusive: Option<u32>,
) -> Result<[u32; SECTION_VOLUME]> {
    let ids = read_palette(src, SECTION_VOLUME, max_global_id_exclusive)?;
    let b = width_for(ids.len());
    let mut local = [0u32; SECTION_VOLUME];
    unpack_into(src, &mut local[..LAYER], b)?;
    for &v in &local[..LAYER] {
        check_index(v, ids.len())?;
    }
    let m = take(src, 2)?;
    let mask = u16::from_le_bytes([m[0], m[1]]);
    if mask & 0x8000 != 0 {
        return Err(SectionCodecError::Mask);
    }
    for y in 1..SIDE {
        let i = y * LAYER;
        if mask & (1u16 << (y - 1)) == 0 {
            local.copy_within(i - LAYER..i, i);
        } else {
            let mut delta = [0u32; LAYER];
            unpack_into(src, &mut delta, b)?;
            if delta.iter().all(|&d| d == 0) {
                return Err(SectionCodecError::Mask);
            }
            for (j, d) in delta.into_iter().enumerate() {
                let v = local[i - LAYER + j] ^ d;
                check_index(v, ids.len())?;
                local[i + j] = v;
            }
        }
    }
    materialize(&ids, local)
}
fn read_rle<const N: usize>(
    src: &mut &[u8],
    index: fn(usize) -> usize,
    max_global_id_exclusive: Option<u32>,
) -> Result<[u32; N]> {
    let ids = read_palette(src, N, max_global_id_exclusive)?;
    let n = bounded_count(src, N)?;
    if n == 0 {
        return Err(SectionCodecError::Run);
    }
    let mut local = [0u32; N];
    let mut pos = 0usize;
    let mut last = None;
    for _ in 0..n {
        let len = read_var_u32(src)?
            .checked_add(1)
            .ok_or(SectionCodecError::Run)?;
        let len = usize::try_from(len).map_err(|_| SectionCodecError::Run)?;
        let finish = pos.checked_add(len).ok_or(SectionCodecError::Run)?;
        if finish > N {
            return Err(SectionCodecError::Run);
        }
        let id = read_var_u32(src)?;
        check_index(id, ids.len())?;
        if last == Some(id) {
            return Err(SectionCodecError::Run);
        }
        for p in pos..finish {
            local[index(p)] = id;
        }
        pos = finish;
        last = Some(id);
    }
    if pos != N {
        return Err(SectionCodecError::Run);
    }
    materialize(&ids, local)
}
fn read_columns(
    src: &mut &[u8],
    max_global_id_exclusive: Option<u32>,
) -> Result<[u32; SECTION_VOLUME]> {
    let ids = read_palette(src, SECTION_VOLUME, max_global_id_exclusive)?;
    let width = width_for(ids.len());
    let size = packed_len(LAYER, 5 + 3 * width as usize)?;
    let mut br = BitReader::new(take(src, size)?);
    let mut local = [0u32; SECTION_VOLUME];
    for z in 0..SIDE {
        for x in 0..SIDE {
            let c = Column {
                h: br.read(5)? as u8,
                fill: br.read(width)?,
                surface: br.read(width)?,
                above: br.read(width)?,
            };
            c.validate(ids.len())?;
            for y in 0..SIDE {
                local[section_block_index(x, y, z)] = c.at(y);
            }
        }
    }
    br.finish()?;
    materialize(&ids, local)
}
fn read_direct(
    src: &mut &[u8],
    max_global_id_exclusive: Option<u32>,
) -> Result<[u32; SECTION_VOLUME]> {
    let ids = read_palette(src, MAX_DIRECT_PALETTE, max_global_id_exclusive)?;
    if ids.len() < 2 {
        return Err(SectionCodecError::Palette);
    }
    let width = width_for(ids.len());
    let size = packed_len(SECTION_VOLUME, width as usize)?;
    let mut reader = BitReader::new(take(src, size)?);
    let mut used = vec![false; ids.len()];
    let mut out = [0; SECTION_VOLUME];
    for value in &mut out {
        let index = check_index(reader.read(width)?, ids.len())?;
        used[index] = true;
        *value = ids[index];
    }
    reader.finish()?;
    if used.contains(&false) {
        return Err(SectionCodecError::Palette);
    }
    Ok(out)
}
fn decode_section_array(
    mode: SectionMode,
    mut src: &[u8],
    max_global_id_exclusive: Option<u32>,
) -> Result<[u32; SECTION_VOLUME]> {
    let out = match mode {
        SectionMode::Uniform => {
            [read_global_id(&mut src, max_global_id_exclusive)?; SECTION_VOLUME]
        }
        SectionMode::YLayerUniform => {
            let mut out = [0; SECTION_VOLUME];
            for layer in out.as_chunks_mut::<LAYER>().0 {
                layer.fill(read_global_id(&mut src, max_global_id_exclusive)?);
            }
            out
        }
        SectionMode::SparseDiff => read_sparse(&mut src, max_global_id_exclusive)?,
        SectionMode::YSliceXorBitpacked => read_slice(&mut src, max_global_id_exclusive)?,
        SectionMode::Morton3DRle => {
            read_rle::<SECTION_VOLUME>(&mut src, morton_linear, max_global_id_exclusive)?
        }
        SectionMode::ColumnHeightExtrusion => read_columns(&mut src, max_global_id_exclusive)?,
        SectionMode::DirectBitpacked => read_direct(&mut src, max_global_id_exclusive)?,
    };
    end(src)?;
    Ok(out)
}
pub fn decode_section(bytes: &[u8]) -> Result<[u32; SECTION_VOLUME]> {
    let mode = inspect_section_mode(bytes)?;
    decode_section_array(mode, &bytes[1..], None)
}
fn decode_compact(
    bytes: &[u8],
    max_global_id_exclusive: Option<u32>,
) -> Result<DecodedSectionCompact> {
    let mode = inspect_section_mode(bytes)?;
    let mut src = &bytes[1..];
    if mode == SectionMode::Uniform {
        let id = read_global_id(&mut src, max_global_id_exclusive)?;
        end(src)?;
        return Ok(DecodedSectionCompact::Uniform(id));
    }
    Ok(DecodedSectionCompact::Dense(Box::new(
        decode_section_array(mode, src, max_global_id_exclusive)?,
    )))
}
/// Strict section decode, retaining the constant-size representation of tag 0.
pub fn decode_section_compact(bytes: &[u8]) -> Result<DecodedSectionCompact> {
    decode_compact(bytes, None)
}
/// Validates IDs while parsing the uniform, layer, sparse or local palette
/// payload, without an extra scan of the materialized section.
pub fn decode_section_checked(
    bytes: &[u8],
    max_global_id_exclusive: u32,
) -> Result<DecodedSectionCompact> {
    decode_compact(bytes, Some(max_global_id_exclusive))
}

// Biome modes use the same palette and bit order; RLE traverses the original
// linear (by << 4) | (bz << 2) | bx order, not Morton. Max width 6.
fn biome_bitpacked(p: &Palette<BIOME_SECTION_VOLUME>) -> Result<Vec<u8>> {
    let mut out = header(1, &p.ids);
    pack_into(&mut out, p.local.iter().copied(), width_for(p.ids.len()))?;
    Ok(out)
}
pub fn encode_biomes_best(biomes: &[u32; BIOME_SECTION_VOLUME]) -> Vec<u8> {
    let p = palette(biomes);
    let mut best = rle(2, &p, linear);
    if let Some(v) = uniform(biomes) {
        prefer(&mut best, v);
    }
    if let Ok(v) = biome_bitpacked(&p) {
        prefer(&mut best, v);
    }
    best
}
pub fn decode_biomes(bytes: &[u8]) -> Result<[u32; BIOME_SECTION_VOLUME]> {
    if bytes.len() > MAX_BIOME_BYTES {
        return Err(SectionCodecError::Limit);
    }
    let mut src = bytes;
    let tag = byte(&mut src)?;
    let out = match tag {
        0 => [read_var_u32(&mut src)?; BIOME_SECTION_VOLUME],
        1 => {
            let ids = read_palette(&mut src, BIOME_SECTION_VOLUME, None)?;
            let mut local = [0u32; BIOME_SECTION_VOLUME];
            unpack_into(&mut src, &mut local, width_for(ids.len()))?;
            materialize(&ids, local)?
        }
        2 => read_rle::<BIOME_SECTION_VOLUME>(&mut src, linear, None)?,
        _ => return Err(SectionCodecError::UnknownBiomeMode(tag)),
    };
    end(src)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    const MODES: [SectionMode; 6] = [
        SectionMode::Uniform,
        SectionMode::YLayerUniform,
        SectionMode::SparseDiff,
        SectionMode::YSliceXorBitpacked,
        SectionMode::Morton3DRle,
        SectionMode::ColumnHeightExtrusion,
    ];
    fn section(f: impl Fn(usize, usize, usize) -> u32) -> [u32; SECTION_VOLUME] {
        std::array::from_fn(|i| f(i & 15, i >> 8, (i >> 4) & 15))
    }
    fn floor() -> [u32; SECTION_VOLUME] {
        section(|_, y, _| if y == 0 { 11 } else { 0 })
    }
    fn lamps() -> [u32; SECTION_VOLUME] {
        let mut s = [0; SECTION_VOLUME];
        for i in 0..10 {
            s[13 + i * 397] = 8;
        }
        s
    }
    fn walls() -> [u32; SECTION_VOLUME] {
        section(|x, _, _| if x.is_multiple_of(2) { 7 } else { 0 })
    }
    fn rooms() -> [u32; SECTION_VOLUME] {
        section(|x, y, z| ((x / 8) | ((y / 8) << 1) | ((z / 8) << 2)) as u32)
    }
    // x-parity changes h by 7 at fixed z. Surface cells cannot occupy both
    // Morton-adjacent x pairs; many separated runs, broad Y changes.
    fn hills() -> [u32; SECTION_VOLUME] {
        section(|x, y, z| {
            let h = 1 + (x * 7 + z * 11) % 14;
            if y < h {
                1
            } else if y == h {
                2
            } else {
                0
            }
        })
    }
    fn roundtrip(s: &[u32; SECTION_VOLUME], mode: SectionMode) {
        let b = encode_section_with_mode(s, mode).unwrap();
        assert_eq!(inspect_section_mode(&b).unwrap(), mode);
        assert_eq!(decode_section(&b).unwrap(), *s);
        assert_eq!(b, encode_section_with_mode(s, mode).unwrap());
    }
    fn selected(s: &[u32; SECTION_VOLUME], mode: SectionMode) {
        let b = encode_section_best(s);
        assert_eq!(inspect_section_mode(&b).unwrap(), mode);
        let exact = MODES
            .into_iter()
            .filter_map(|m| encode_section_with_mode(s, m).ok())
            .min_by_key(|v| (v.len(), v[0]))
            .unwrap();
        assert_eq!(b, exact);
        assert_eq!(decode_section(&b).unwrap(), *s);
    }
    #[test]
    fn uniform_roundtrip() {
        let s = [0; SECTION_VOLUME];
        roundtrip(&s, SectionMode::Uniform);
        assert_eq!(encode_section_best(&s), [0, 0]);
        roundtrip(&[u32::MAX; SECTION_VOLUME], SectionMode::Uniform);
    }
    #[test]
    fn layer_roundtrip() {
        roundtrip(&floor(), SectionMode::YLayerUniform);
        assert_eq!(
            encode_section_with_mode(&floor(), SectionMode::YLayerUniform)
                .unwrap()
                .len(),
            17
        );
    }
    #[test]
    fn sparse_roundtrip() {
        roundtrip(&lamps(), SectionMode::SparseDiff);
        let mut s = [9; SECTION_VOLUME];
        s[0] = u32::MAX;
        s[1] = 0;
        s[4095] = 5;
        roundtrip(&s, SectionMode::SparseDiff);
    }
    #[test]
    fn slices_roundtrip() {
        let s = section(|x, y, z| ((x + z + y / 3) % 3) as u32);
        roundtrip(&s, SectionMode::YSliceXorBitpacked);
        roundtrip(&walls(), SectionMode::YSliceXorBitpacked);
    }
    #[test]
    fn morton_roundtrip() {
        roundtrip(&rooms(), SectionMode::Morton3DRle);
        let s = std::array::from_fn(|i| u32::MAX - i as u32);
        roundtrip(&s, SectionMode::Morton3DRle);
    }
    #[test]
    fn column_roundtrip() {
        roundtrip(&hills(), SectionMode::ColumnHeightExtrusion);
    }
    #[test]
    fn column_edges() {
        // z=0 columns exercise h=0, h=15, h=16 and genuine 3-value profile.
        let s = section(|x, y, z| {
            if z != 0 {
                9
            } else {
                match x {
                    0 => {
                        if y == 0 {
                            1
                        } else {
                            2
                        }
                    }
                    1 => {
                        if y < 15 {
                            3
                        } else {
                            4
                        }
                    }
                    2 => 5,
                    3 => {
                        if y < 5 {
                            6
                        } else if y == 5 {
                            7
                        } else {
                            8
                        }
                    }
                    _ => 9,
                }
            }
        });
        let p = palette(&s);
        assert_eq!(column_of(&p, 0, 0).unwrap().h, 0);
        assert_eq!(column_of(&p, 1, 0).unwrap().h, 15);
        assert_eq!(column_of(&p, 2, 0).unwrap().h, 16);
        roundtrip(&s, SectionMode::ColumnHeightExtrusion);
        let bad = section(|_, y, _| (y % 2) as u32);
        assert_eq!(
            encode_section_with_mode(&bad, SectionMode::ColumnHeightExtrusion),
            Err(SectionCodecError::NotApplicable(
                SectionMode::ColumnHeightExtrusion
            ))
        );
    }
    #[test]
    fn biome_uniform() {
        let s = [u32::MAX; BIOME_SECTION_VOLUME];
        let b = uniform(&s).unwrap();
        assert_eq!(b[0], 0);
        assert_eq!(decode_biomes(&b).unwrap(), s);
        assert_eq!(encode_biomes_best(&s), b);
    }
    #[test]
    fn biome_bits() {
        let s = std::array::from_fn(|i| (i % 2) as u32);
        let b = biome_bitpacked(&palette(&s)).unwrap();
        assert_eq!(b[0], 1);
        assert_eq!(decode_biomes(&b).unwrap(), s);
        assert_eq!(encode_biomes_best(&s), b);
    }
    #[test]
    fn biome_rle() {
        let s = std::array::from_fn(|i| if i < 32 { 0 } else { 8 });
        let b = rle(2, &palette(&s), linear);
        assert_eq!(b[0], 2);
        assert_eq!(decode_biomes(&b).unwrap(), s);
        assert_eq!(encode_biomes_best(&s), b);
    }
    #[test]
    fn morton_bijection() {
        let mut seen = [false; SECTION_VOLUME];
        for c in 0..SECTION_VOLUME {
            let (x, y, z) = morton3d_decode(c);
            assert!(x < 16 && y < 16 && z < 16);
            assert_eq!(morton3d_encode(x, y, z), c);
            let pos = section_block_index(x, y, z);
            assert!(!seen[pos]);
            seen[pos] = true;
        }
        assert!(seen.into_iter().all(|x| x));
        assert_eq!(morton3d_encode(1, 0, 0), 1);
        assert_eq!(morton3d_encode(0, 1, 0), 2);
        assert_eq!(morton3d_encode(0, 0, 1), 4);
    }
    #[test]
    fn selector_uniform() {
        selected(&[0; SECTION_VOLUME], SectionMode::Uniform);
    }
    #[test]
    fn selector_floor() {
        selected(&floor(), SectionMode::YLayerUniform);
    }
    #[test]
    fn selector_sparse() {
        selected(&lamps(), SectionMode::SparseDiff);
    }
    #[test]
    fn selector_extruded_walls() {
        selected(&walls(), SectionMode::YSliceXorBitpacked);
    }
    #[test]
    fn selector_cave_rooms() {
        selected(&rooms(), SectionMode::Morton3DRle);
    }
    #[test]
    fn selector_hills() {
        selected(&hills(), SectionMode::ColumnHeightExtrusion);
    }
    #[test]
    fn tie_prefers_low_tag() {
        let mut b = vec![4, 0, 0];
        prefer(&mut b, vec![3, 0, 0]);
        assert_eq!(b[0], 3);
        prefer(&mut b, vec![5, 1]);
        assert_eq!(b[0], 5);
    }
    #[test]
    fn size_fixture() {
        let b = encode_section_best(&walls());
        let vanilla_min_nonuniform_index_bytes = SECTION_VOLUME * 4 / 8;
        assert!(b.len() * 16 < vanilla_min_nonuniform_index_bytes);
        assert_eq!(decode_section(&b).unwrap(), walls());
    }
    #[test]
    fn maximum_palette_width() {
        let s = std::array::from_fn(|i| u32::MAX - i as u32);
        roundtrip(&s, SectionMode::YSliceXorBitpacked);
        let b = encode_section_best(&s);
        assert_eq!(decode_section(&b).unwrap(), s);
        let bm = std::array::from_fn(|i| u32::MAX - i as u32);
        let b = encode_biomes_best(&bm);
        assert_eq!(decode_biomes(&b).unwrap(), bm);
    }
    #[test]
    fn malformed_tags_truncation_trailing() {
        assert_eq!(decode_section(&[]), Err(SectionCodecError::Truncated));
        assert_eq!(
            decode_section(&[7]),
            Err(SectionCodecError::UnknownSectionMode(7))
        );
        assert_eq!(
            decode_section(&[0, 0x80]),
            Err(SectionCodecError::Truncated)
        );
        assert_eq!(decode_section(&[0, 0, 0]), Err(SectionCodecError::Trailing));
        assert_eq!(
            decode_biomes(&[3]),
            Err(SectionCodecError::UnknownBiomeMode(3))
        );
        assert_eq!(decode_biomes(&[0, 0, 1]), Err(SectionCodecError::Trailing));
        for (mode, s) in [
            (SectionMode::YLayerUniform, floor()),
            (SectionMode::SparseDiff, lamps()),
            (SectionMode::YSliceXorBitpacked, walls()),
            (SectionMode::Morton3DRle, rooms()),
            (SectionMode::ColumnHeightExtrusion, hills()),
        ] {
            let b = encode_section_with_mode(&s, mode).unwrap();
            assert!(decode_section(&b[..b.len() - 1]).is_err());
        }
    }
    #[test]
    fn canonical_varints() {
        for n in [0, 1, 127, 128, 16383, 16384, 0x0fff_ffff, u32::MAX] {
            let mut b = Vec::new();
            write_var_u32(&mut b, n);
            let mut s = b.as_slice();
            assert_eq!(read_var_u32(&mut s).unwrap(), n);
            assert!(s.is_empty());
            assert!(b.len() <= 5);
        }
        assert_eq!(
            read_var_u32(&mut &[0x80, 0][..]),
            Err(SectionCodecError::NonCanonicalVarint)
        );
        assert_eq!(
            read_var_u32(&mut &[0xff, 0xff, 0xff, 0xff, 0x10][..]),
            Err(SectionCodecError::VarintOverflow)
        );
        assert_eq!(
            read_var_u32(&mut &[0xff, 0xff, 0xff, 0xff, 0x80, 0][..]),
            Err(SectionCodecError::VarintOverflow)
        );
        let mut b = Vec::new();
        write_var_usize(&mut b, 300).unwrap();
        assert_eq!(b, [0xac, 2]);
        assert_eq!(read_var_usize(&mut b.as_slice()).unwrap(), 300);
    }
    #[test]
    fn bit_order_padding() {
        let mut w = BitWriter::new();
        for v in 1..=3 {
            w.write(v, 2).unwrap();
        }
        let b = w.finish();
        assert_eq!(b, [0x39]);
        let mut r = BitReader::new(&b);
        for v in 1..=3 {
            assert_eq!(r.read(2).unwrap(), v);
        }
        r.finish().unwrap();
        let mut r = BitReader::new(&[0x80]);
        assert_eq!(r.read(3).unwrap(), 0);
        assert_eq!(r.finish(), Err(SectionCodecError::Padding));
    }
    #[test]
    fn malformed_sparse() {
        let mut b = vec![2, 0, 1];
        write_var_u32(&mut b, 4096);
        b.push(1);
        assert_eq!(decode_section(&b), Err(SectionCodecError::Sparse));
        assert_eq!(
            decode_section(&[2, 0, 1, 0, 0]),
            Err(SectionCodecError::Sparse)
        );
        assert!(encode_section_with_mode(&walls(), SectionMode::SparseDiff).is_err());
    }
    #[test]
    fn malformed_rle() {
        let mut b = vec![4, 1, 0, 1];
        write_var_u32(&mut b, u32::MAX);
        b.push(0);
        assert_eq!(decode_section(&b), Err(SectionCodecError::Run));
        assert_eq!(
            decode_section(&[4, 1, 0, 1, 0xff, 0x1f, 1]),
            Err(SectionCodecError::Index)
        );
        assert_eq!(
            decode_section(&[4, 1, 0, 1, 0, 0]),
            Err(SectionCodecError::Run)
        );
        assert_eq!(
            decode_section(&[4, 1, 0, 2, 0, 0, 0xfe, 0x1f, 0]),
            Err(SectionCodecError::Run)
        );
    }
    #[test]
    fn malformed_palette() {
        assert_eq!(
            decode_section(&[4, 2, 0, 0]),
            Err(SectionCodecError::Palette)
        );
        assert_eq!(
            decode_section(&[4, 2, 0, 1, 1, 0xff, 0x1f, 0]),
            Err(SectionCodecError::Palette)
        );
        let mut b = vec![4];
        write_var_u32(&mut b, 4097);
        assert_eq!(decode_section(&b), Err(SectionCodecError::Limit));
    }
    #[test]
    fn reserved_slice_mask_and_index() {
        let mut b = encode_section_with_mode(&[0; SECTION_VOLUME], SectionMode::YSliceXorBitpacked)
            .unwrap();
        let i = b.len() - 1;
        b[i] |= 0x80;
        assert_eq!(decode_section(&b), Err(SectionCodecError::Mask));
        let mut b = header(3, &[0, 1, 2]);
        let mut values = [0u32; LAYER];
        values[0] = 3;
        pack_into(&mut b, values, 2).unwrap();
        b.extend_from_slice(&[0, 0]);
        assert_eq!(decode_section(&b), Err(SectionCodecError::Index));
        let mut b = header(3, &[0]);
        pack_into(&mut b, [0u32; LAYER], 1).unwrap();
        b.extend_from_slice(&[1, 0]);
        pack_into(&mut b, [0u32; LAYER], 1).unwrap();
        assert_eq!(decode_section(&b), Err(SectionCodecError::Mask));
    }
    #[test]
    fn bad_column() {
        let mut b =
            encode_section_with_mode(&[0; SECTION_VOLUME], SectionMode::ColumnHeightExtrusion)
                .unwrap();
        assert_eq!(&b[..3], &[5, 1, 0]);
        b[3] = 17;
        assert_eq!(decode_section(&b), Err(SectionCodecError::Column));
        b[3] = 16 | 0x40;
        assert_eq!(decode_section(&b), Err(SectionCodecError::Column));
    }
    #[test]
    fn bad_biome_index_run() {
        let mut b = header(1, &[0, 1, 2]);
        pack_into(&mut b, [3u32; BIOME_SECTION_VOLUME], 2).unwrap();
        assert_eq!(decode_biomes(&b), Err(SectionCodecError::Index));
        assert_eq!(
            decode_biomes(&[2, 1, 0, 1, 64, 0]),
            Err(SectionCodecError::Run)
        );
        assert_eq!(
            decode_biomes(&[2, 1, 0, 1, 62, 0]),
            Err(SectionCodecError::Run)
        );
    }
}
