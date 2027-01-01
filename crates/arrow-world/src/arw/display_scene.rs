#![forbid(unsafe_code)]

// ARWWLD01 stream 5A: self-contained raw scene substream. The outer container
// treats these bytes as opaque. All float payloads are archived as IEEE bits;
// do NOT normalize quaternions, parse/rewrite component JSON, or convert NBT.
// Actual importer must supply all original unknown NBT/component bytes; this
// codec cannot recover information already discarded by a lossy extractor.
use glam::{DVec3, Quat, Vec3};
use std::collections::{BTreeMap, BTreeSet};

const MAGIC: &[u8; 8] = b"ARWDSC01";
const MAX_STREAM: usize = 256 * 1024 * 1024;
const MAX_EXPANDED: usize = 512 * 1024 * 1024;
// Conservative source cap leaves headroom for shared template cache + expanded
// entity copies, tree slots and metadata on decode; reject rather than truncate.
const MAX_SOURCE_BYTES: usize = MAX_EXPANDED / 5;
const MAX_STRING_LEN: usize = 1_048_576;
const MAX_STRINGS: usize = 262_144;
const MAX_TEMPLATES: usize = 262_144;
const MAX_ENTITIES: usize = 1_000_000;
const MAX_BUCKETS: usize = 262_144;
const MAX_LIST: usize = 65_536;
const MAX_BLOB: usize = 32 * 1024 * 1024;
const MAX_DEPTH: usize = 16;
const FLOATS: usize = 19;
const HAS_UUID: u16 = 1;
const HAS_EXTRA: u16 = 2;
const EXACT_ABS_POS: u16 = 4;
const HAS_CHILDREN: u16 = 8;
const KNOWN_FLAGS: u16 = HAS_UUID | HAS_EXTRA | EXACT_ABS_POS | HAS_CHILDREN;
pub const UNINDEXABLE_ANCHOR: (i32, i32) = (i32::MIN, i32::MIN);

#[derive(Debug, thiserror::Error)]
pub enum DisplaySceneError {
    #[error("invalid display scene: {0}")]
    Invalid(&'static str),
    #[error("truncated display scene")]
    Truncated,
    #[error("display scene limit: {0}")]
    Limit(&'static str),
    #[error("display scene arithmetic overflow")]
    Overflow,
    #[error("invalid UTF-8 in scene")]
    Utf8,
}
type R<T> = Result<T, DisplaySceneError>;
fn invalid<T>(s: &'static str) -> R<T> {
    Err(DisplaySceneError::Invalid(s))
}
fn cap(n: usize, max: usize, what: &'static str) -> R<usize> {
    if n <= max {
        Ok(n)
    } else {
        Err(DisplaySceneError::Limit(what))
    }
}
fn plus(a: usize, b: usize) -> R<usize> {
    a.checked_add(b).ok_or(DisplaySceneError::Overflow)
}
fn times(a: usize, b: usize) -> R<usize> {
    a.checked_mul(b).ok_or(DisplaySceneError::Overflow)
}
#[derive(Default)]
struct Budget {
    bytes: usize,
    entities: usize,
}
impl Budget {
    fn add(&mut self, n: usize) -> R<()> {
        self.bytes = cap(plus(self.bytes, n)?, MAX_EXPANDED, "expanded bytes")?;
        Ok(())
    }
    fn rows(&mut self, n: usize) -> R<()> {
        self.entities = cap(plus(self.entities, n)?, MAX_ENTITIES, "entity count")?;
        self.add(times(n, 384)?)
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum SceneDisplayKind {
    Block {
        block_state: String,
        properties: Vec<(String, String)>,
    },
    Item {
        item_id: String,
        display_transform: u8,
        count: i32,
        item_model: Option<String>,
        custom_model_data_floats: Vec<f32>,
        custom_model_data_flags: Vec<bool>,
        custom_model_data_strings: Vec<String>,
        custom_model_data_colors: Vec<i32>,
        dyed_color: Option<i32>,
        enchant_glint: Option<bool>,
        custom_data_nbt: Option<Vec<u8>>,
        extra_components_nbt: Vec<(String, Vec<u8>)>,
    },
    Text {
        text_json: String,
        line_width: i32,
        background: i32,
        text_opacity: u8,
        flags: u8,
    },
    Interaction {
        width: f32,
        height: f32,
        response: bool,
    },
}
#[derive(Debug, Clone, PartialEq)]
pub struct DisplaySceneEntity {
    pub uuid: Option<[u8; 16]>,
    pub kind: SceneDisplayKind,
    pub pos: DVec3,
    pub yaw: f32,
    pub pitch: f32,
    pub translation: Vec3,
    pub left_rotation: Quat,
    pub right_rotation: Quat,
    pub scale: Vec3,
    pub view_range: f32,
    pub width: f32,
    pub height: f32,
    pub shadow_radius: f32,
    pub shadow_strength: f32,
    pub glow_color_override: Option<i32>,
    pub brightness: Option<(u8, u8)>,
    pub billboard: u8,
    pub interpolation_duration: i32,
    pub teleport_duration: i32,
    pub tags: Vec<String>,
    pub passengers: Vec<DisplaySceneEntity>,
    pub extra_nbt: Vec<(String, Vec<u8>)>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct MacroDisplayRecord {
    pub anchor_chunk: (i32, i32),
    pub effective_view_blocks: f32,
    pub entity: DisplaySceneEntity,
}
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DisplayScene {
    pub chunk_buckets: BTreeMap<(i32, i32), Vec<DisplaySceneEntity>>,
    pub macro_displays: Vec<MacroDisplayRecord>,
}

fn chunk_axis(v: f64) -> Option<i32> {
    // Exact floor/div_euclid, reject before float -> integer conversion.
    // These bounds describe i32 CHUNKS, not an actual live world border.
    let f = v.floor();
    let min = f64::from(i32::MIN) * 16.0;
    let end = (f64::from(i32::MAX) + 1.0) * 16.0;
    if !f.is_finite() || f < min || f >= end {
        return None;
    }
    i32::try_from((f as i64).div_euclid(16)).ok()
}
pub fn live_anchor_chunk(e: &DisplaySceneEntity) -> Option<(i32, i32)> {
    Some((chunk_axis(e.pos.x)?, chunk_axis(e.pos.z)?))
}
fn walk<'a>(
    root: &'a DisplaySceneEntity,
    mut f: impl FnMut(&'a DisplaySceneEntity) -> R<()>,
) -> R<()> {
    let mut stack = vec![(root, 1usize)];
    let mut seen = 0usize;
    while let Some((e, d)) = stack.pop() {
        cap(d, MAX_DEPTH, "passenger depth")?;
        seen = plus(seen, 1)?;
        cap(seen, MAX_ENTITIES, "entity count")?;
        f(e)?;
        cap(e.passengers.len(), MAX_LIST, "passenger count")?;
        cap(
            plus(stack.len(), e.passengers.len())?,
            MAX_ENTITIES,
            "pending entities",
        )?;
        stack.extend(e.passengers.iter().rev().map(|p| (p, d + 1)));
    }
    Ok(())
}
fn sane(e: &DisplaySceneEntity) -> bool {
    let f = [
        e.yaw,
        e.pitch,
        e.view_range,
        e.width,
        e.height,
        e.shadow_radius,
        e.shadow_strength,
    ];
    e.pos.is_finite()
        && e.pos.abs().max_element() <= 30_000_000.0
        && live_anchor_chunk(e).is_some()
        && f.into_iter().all(f32::is_finite)
        && [
            e.view_range,
            e.width,
            e.height,
            e.shadow_radius,
            e.shadow_strength,
        ]
        .into_iter()
        .all(|x| x >= 0.0)
        && e.translation.is_finite()
        && e.scale.is_finite()
        && e.left_rotation.to_array().into_iter().all(f32::is_finite)
        && e.right_rotation.to_array().into_iter().all(f32::is_finite)
        && e.brightness.is_none_or(|(b, s)| b <= 15 && s <= 15)
        && match &e.kind {
            SceneDisplayKind::Item {
                count,
                custom_model_data_floats,
                ..
            } => *count > 0 && custom_model_data_floats.iter().all(|x| x.is_finite()),
            SceneDisplayKind::Interaction { width, height, .. } => {
                width.is_finite() && height.is_finite() && *width >= 0.0 && *height >= 0.0
            }
            _ => true,
        }
}
/// Basic numeric safety for mounting. Native registry, entity permissions,
/// quaternion/render semantics and loaded-world validation are also required.
pub fn validate_live(e: &DisplaySceneEntity) -> R<()> {
    walk(e, |v| {
        if sane(v) {
            Ok(())
        } else {
            invalid("invalid live display numeric state")
        }
    })
}
pub fn is_macro_display(e: &DisplaySceneEntity) -> bool {
    let mut large = false;
    let ok = walk(e, |v| {
        large |= v.view_range > 1.5
            || v.scale.abs().max_element() > 16.0
            || v.width > 16.0
            || v.height > 16.0;
        Ok(())
    });
    large || ok.is_err()
}
fn requires_macro(e: &DisplaySceneEntity) -> bool {
    is_macro_display(e) || validate_live(e).is_err()
}
// Conservative index hint for the requested view-range profile: root-relative
// descendant distance + visual range + loose transform/extent envelope. It is
// NOT native/client visibility authority. Invalid/unbounded archive geometry
// yields infinity and must not be mounted. Round finite radius outward.
pub fn effective_view_blocks(e: &DisplaySceneEntity) -> f32 {
    if validate_live(e).is_err() {
        return f32::INFINITY;
    }
    let mut radius = 0.0f64;
    let ok = walk(e, |v| {
        let offset = (v.pos - e.pos).length();
        let qbound = |q: Quat| {
            let n = q
                .to_array()
                .into_iter()
                .map(|f| f64::from(f).abs())
                .sum::<f64>();
            (1.0 + 2.0 * n * n).max(1.0)
        };
        let translate = v
            .translation
            .to_array()
            .into_iter()
            .map(|f| f64::from(f).abs())
            .sum::<f64>();
        let geometry = (1.0 + f64::from(v.width) + f64::from(v.height))
            * f64::from(v.scale.abs().max_element()).max(1.0)
            * qbound(v.left_rotation)
            * qbound(v.right_rotation);
        let hit = offset
            + f64::from(v.view_range) * 64.0
            + translate
            + geometry
            + f64::from(v.shadow_radius);
        radius = radius.max(hit);
        Ok(())
    });
    if ok.is_err() || !radius.is_finite() || radius > f64::from(f32::MAX) {
        return f32::INFINITY;
    }
    let r = radius as f32;
    if f64::from(r) < radius {
        f32::from_bits(r.to_bits() + 1)
    } else {
        r
    }
}

fn shuffle_checked(src: &[u8], elem_size: usize, reverse: bool) -> R<Vec<u8>> {
    cap(src.len(), MAX_STREAM, "shuffle bytes")?;
    if elem_size == 0 || !src.len().is_multiple_of(elem_size) {
        return invalid("shuffle element size");
    }
    if src.is_empty() {
        return Ok(vec![]);
    }
    let n = src.len() / elem_size;
    let mut out = vec![0; src.len()];
    for b in 0..elem_size {
        for i in 0..n {
            if reverse {
                out[i * elem_size + b] = src[b * n + i];
            } else {
                out[b * n + i] = src[i * elem_size + b];
            }
        }
    }
    Ok(out)
}
/// Checked API used for archival encoding; infallible compatibility wrapper
/// returns no output on invalid shape/over-limit rather than allocating blindly.
pub fn try_byte_shuffle(src: &[u8], elem_size: usize) -> R<Vec<u8>> {
    shuffle_checked(src, elem_size, false)
}
pub fn byte_shuffle(src: &[u8], elem_size: usize) -> Vec<u8> {
    try_byte_shuffle(src, elem_size).unwrap_or_default()
}
pub fn byte_unshuffle(src: &[u8], elem_size: usize) -> R<Vec<u8>> {
    shuffle_checked(src, elem_size, true)
}

#[derive(Default)]
struct W {
    b: Vec<u8>,
}
impl W {
    fn put(&mut self, b: &[u8]) -> R<()> {
        cap(plus(self.b.len(), b.len())?, MAX_STREAM, "encoded bytes")?;
        self.b.extend_from_slice(b);
        Ok(())
    }
    fn u8(&mut self, x: u8) -> R<()> {
        self.put(&[x])
    }
    fn bool(&mut self, x: bool) -> R<()> {
        self.u8(u8::from(x))
    }
    fn u16(&mut self, x: u16) -> R<()> {
        self.put(&x.to_le_bytes())
    }
    fn u32(&mut self, x: u32) -> R<()> {
        self.put(&x.to_le_bytes())
    }
    fn i32(&mut self, x: i32) -> R<()> {
        self.put(&x.to_le_bytes())
    }
    fn u64(&mut self, x: u64) -> R<()> {
        self.put(&x.to_le_bytes())
    }
    fn f32(&mut self, x: f32) -> R<()> {
        self.u32(x.to_bits())
    }
    fn var(&mut self, x: usize) -> R<()> {
        let mut v = u32::try_from(x).map_err(|_| DisplaySceneError::Overflow)?;
        loop {
            let b = (v & 127) as u8;
            v >>= 7;
            if v == 0 {
                return self.u8(b);
            }
            self.u8(b | 128)?;
        }
    }
    fn blob(&mut self, x: &[u8]) -> R<()> {
        cap(x.len(), MAX_BLOB, "opaque blob")?;
        self.var(x.len())?;
        self.put(x)
    }
}
struct Rd<'a> {
    b: &'a [u8],
    i: usize,
}
impl<'a> Rd<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, i: 0 }
    }
    fn remaining(&self) -> usize {
        self.b.len() - self.i
    }
    fn take(&mut self, n: usize) -> R<&'a [u8]> {
        let end = plus(self.i, n)?;
        let v = self
            .b
            .get(self.i..end)
            .ok_or(DisplaySceneError::Truncated)?;
        self.i = end;
        Ok(v)
    }
    fn fixed<const N: usize>(&mut self) -> R<[u8; N]> {
        self.take(N)?
            .try_into()
            .map_err(|_| DisplaySceneError::Truncated)
    }
    fn u8(&mut self) -> R<u8> {
        Ok(self.fixed::<1>()?[0])
    }
    fn bool(&mut self) -> R<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => invalid("boolean"),
        }
    }
    fn u16(&mut self) -> R<u16> {
        Ok(u16::from_le_bytes(self.fixed()?))
    }
    fn u32(&mut self) -> R<u32> {
        Ok(u32::from_le_bytes(self.fixed()?))
    }
    fn i32(&mut self) -> R<i32> {
        Ok(i32::from_le_bytes(self.fixed()?))
    }
    fn u64(&mut self) -> R<u64> {
        Ok(u64::from_le_bytes(self.fixed()?))
    }
    fn f32(&mut self) -> R<f32> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn var(&mut self) -> R<usize> {
        let mut v = 0u32;
        for i in 0..5 {
            let b = self.u8()?;
            if i == 4 && b & 0xf0 != 0 {
                return invalid("VarInt overflow");
            }
            v |= u32::from(b & 127) << (7 * i);
            if b & 128 == 0 {
                if i > 0 && b == 0 {
                    return invalid("noncanonical VarInt");
                }
                return usize::try_from(v).map_err(|_| DisplaySceneError::Overflow);
            }
        }
        invalid("VarInt length")
    }
    fn count(&mut self, max: usize, what: &'static str) -> R<usize> {
        let n = cap(self.var()?, max, what)?;
        if n > self.remaining() {
            Err(DisplaySceneError::Truncated)
        } else {
            Ok(n)
        }
    }
    fn blob(&mut self, budget: &mut Budget) -> R<Vec<u8>> {
        let n = self.count(MAX_BLOB, "opaque bytes")?;
        budget.add(n)?;
        Ok(self.take(n)?.to_vec())
    }
    fn done(&self) -> R<()> {
        if self.remaining() == 0 {
            Ok(())
        } else {
            invalid("trailing scene bytes")
        }
    }
}

#[derive(Default)]
struct Pool {
    strings: Vec<String>,
    ids: BTreeMap<String, usize>,
}
impl Pool {
    fn put(&self, w: &mut W, s: &str) -> R<()> {
        w.var(
            *self
                .ids
                .get(s)
                .ok_or(DisplaySceneError::Invalid("string pool key"))?,
        )
    }
}
fn string(r: &mut Rd<'_>, pool: &[&str], budget: &mut Budget) -> R<String> {
    let s = *pool
        .get(r.var()?)
        .ok_or(DisplaySceneError::Invalid("string pool index"))?;
    budget.add(plus(s.len(), 24)?)?;
    Ok(s.to_owned())
}
fn collect_strings(
    e: &DisplaySceneEntity,
    set: &mut BTreeSet<String>,
    budget: &mut Budget,
) -> R<()> {
    fn one(s: &str, set: &mut BTreeSet<String>, budget: &mut Budget) -> R<()> {
        cap(s.len(), MAX_STRING_LEN, "string length")?;
        budget.add(plus(s.len(), 24)?)?;
        if !set.contains(s) {
            cap(plus(set.len(), 1)?, MAX_STRINGS, "string pool")?;
            set.insert(s.into());
        }
        Ok(())
    }
    fn blobs(xs: &[(String, Vec<u8>)], set: &mut BTreeSet<String>, b: &mut Budget) -> R<()> {
        cap(xs.len(), MAX_LIST, "opaque list")?;
        for (k, v) in xs {
            one(k, set, b)?;
            cap(v.len(), MAX_BLOB, "opaque bytes")?;
            b.add(plus(v.len(), 24)?)?;
        }
        Ok(())
    }
    match &e.kind {
        SceneDisplayKind::Block {
            block_state,
            properties,
        } => {
            one(block_state, set, budget)?;
            cap(properties.len(), MAX_LIST, "block properties")?;
            for (k, v) in properties {
                one(k, set, budget)?;
                one(v, set, budget)?;
            }
        }
        SceneDisplayKind::Item {
            item_id,
            item_model,
            custom_model_data_floats,
            custom_model_data_flags,
            custom_model_data_strings,
            custom_model_data_colors,
            custom_data_nbt,
            extra_components_nbt,
            ..
        } => {
            one(item_id, set, budget)?;
            if let Some(v) = item_model {
                one(v, set, budget)?;
            }
            for (n, width) in [
                (custom_model_data_floats.len(), 4),
                (custom_model_data_flags.len(), 1),
                (custom_model_data_colors.len(), 4),
            ] {
                cap(n, MAX_LIST, "model data")?;
                budget.add(times(n, width)?)?;
            }
            cap(custom_model_data_strings.len(), MAX_LIST, "model strings")?;
            for v in custom_model_data_strings {
                one(v, set, budget)?;
            }
            if let Some(b) = custom_data_nbt {
                cap(b.len(), MAX_BLOB, "custom NBT")?;
                budget.add(b.len())?;
            }
            blobs(extra_components_nbt, set, budget)?;
        }
        SceneDisplayKind::Text { text_json, .. } => one(text_json, set, budget)?,
        SceneDisplayKind::Interaction { .. } => {}
    }
    cap(e.tags.len(), MAX_LIST, "tags")?;
    for v in &e.tags {
        one(v, set, budget)?;
    }
    blobs(&e.extra_nbt, set, budget)
}
fn put_strings(w: &mut W, p: &Pool, v: &[String]) -> R<()> {
    cap(v.len(), MAX_LIST, "strings")?;
    w.var(v.len())?;
    for s in v {
        p.put(w, s)?;
    }
    Ok(())
}
fn get_strings(r: &mut Rd<'_>, p: &[&str], b: &mut Budget) -> R<Vec<String>> {
    let n = r.count(MAX_LIST, "strings")?;
    b.add(times(n, 24)?)?;
    (0..n).map(|_| string(r, p, b)).collect()
}
fn put_blobs(w: &mut W, p: &Pool, v: &[(String, Vec<u8>)]) -> R<()> {
    cap(v.len(), MAX_LIST, "opaque list")?;
    w.var(v.len())?;
    for (k, b) in v {
        p.put(w, k)?;
        w.blob(b)?;
    }
    Ok(())
}
fn get_blobs(r: &mut Rd<'_>, p: &[&str], b: &mut Budget) -> R<Vec<(String, Vec<u8>)>> {
    let n = r.count(MAX_LIST, "opaque list")?;
    b.add(times(n, 48)?)?;
    (0..n).map(|_| Ok((string(r, p, b)?, r.blob(b)?))).collect()
}
fn put_opt_i32(w: &mut W, v: Option<i32>) -> R<()> {
    w.bool(v.is_some())?;
    if let Some(x) = v {
        w.i32(x)?;
    }
    Ok(())
}
fn get_opt_i32(r: &mut Rd<'_>) -> R<Option<i32>> {
    if r.bool()? {
        Ok(Some(r.i32()?))
    } else {
        Ok(None)
    }
}
fn put_kind(w: &mut W, p: &Pool, k: &SceneDisplayKind) -> R<()> {
    match k {
        SceneDisplayKind::Block {
            block_state,
            properties,
        } => {
            w.u8(0)?;
            p.put(w, block_state)?;
            w.var(cap(properties.len(), MAX_LIST, "properties")?)?;
            for (k, v) in properties {
                p.put(w, k)?;
                p.put(w, v)?;
            }
            Ok(())
        }
        SceneDisplayKind::Item {
            item_id,
            display_transform,
            count,
            item_model,
            custom_model_data_floats,
            custom_model_data_flags,
            custom_model_data_strings,
            custom_model_data_colors,
            dyed_color,
            enchant_glint,
            custom_data_nbt,
            extra_components_nbt,
        } => {
            w.u8(1)?;
            p.put(w, item_id)?;
            w.u8(*display_transform)?;
            w.i32(*count)?;
            w.bool(item_model.is_some())?;
            if let Some(s) = item_model {
                p.put(w, s)?;
            }
            w.var(cap(
                custom_model_data_floats.len(),
                MAX_LIST,
                "model floats",
            )?)?;
            let mut raw = Vec::with_capacity(times(custom_model_data_floats.len(), 4)?);
            for v in custom_model_data_floats {
                raw.extend_from_slice(&v.to_bits().to_le_bytes());
            }
            w.put(&shuffle_checked(&raw, 4, false)?)?;
            w.var(cap(custom_model_data_flags.len(), MAX_LIST, "model flags")?)?;
            for v in custom_model_data_flags {
                w.bool(*v)?;
            }
            put_strings(w, p, custom_model_data_strings)?;
            w.var(cap(
                custom_model_data_colors.len(),
                MAX_LIST,
                "model colors",
            )?)?;
            for v in custom_model_data_colors {
                w.i32(*v)?;
            }
            put_opt_i32(w, *dyed_color)?;
            w.u8(match enchant_glint {
                None => 0,
                Some(false) => 1,
                Some(true) => 2,
            })?;
            w.bool(custom_data_nbt.is_some())?;
            if let Some(b) = custom_data_nbt {
                w.blob(b)?;
            }
            put_blobs(w, p, extra_components_nbt)
        }
        SceneDisplayKind::Text {
            text_json,
            line_width,
            background,
            text_opacity,
            flags,
        } => {
            w.u8(2)?;
            p.put(w, text_json)?;
            w.i32(*line_width)?;
            w.i32(*background)?;
            w.u8(*text_opacity)?;
            w.u8(*flags)
        }
        SceneDisplayKind::Interaction {
            width,
            height,
            response,
        } => {
            w.u8(3)?;
            w.f32(*width)?;
            w.f32(*height)?;
            w.bool(*response)
        }
    }
}
fn get_kind(r: &mut Rd<'_>, p: &[&str], b: &mut Budget) -> R<SceneDisplayKind> {
    Ok(match r.u8()? {
        0 => {
            let block_state = string(r, p, b)?;
            let n = r.count(MAX_LIST, "properties")?;
            b.add(times(n, 48)?)?;
            let properties = (0..n)
                .map(|_| Ok((string(r, p, b)?, string(r, p, b)?)))
                .collect::<R<Vec<_>>>()?;
            SceneDisplayKind::Block {
                block_state,
                properties,
            }
        }
        1 => {
            let item_id = string(r, p, b)?;
            let display_transform = r.u8()?;
            let count = r.i32()?;
            let item_model = if r.bool()? {
                Some(string(r, p, b)?)
            } else {
                None
            };
            let n = r.count(MAX_LIST, "model floats")?;
            let bytes = times(n, 4)?;
            b.add(bytes)?;
            let col = r.take(bytes)?;
            let custom_model_data_floats = (0..n)
                .map(|i| Ok(f32::from_bits(shuffled32(col, n, 0, i)?)))
                .collect::<R<Vec<_>>>()?;
            let n = r.count(MAX_LIST, "model flags")?;
            b.add(n)?;
            let custom_model_data_flags = (0..n).map(|_| r.bool()).collect::<R<Vec<_>>>()?;
            let custom_model_data_strings = get_strings(r, p, b)?;
            let n = r.count(MAX_LIST, "model colors")?;
            b.add(times(n, 4)?)?;
            let custom_model_data_colors = (0..n).map(|_| r.i32()).collect::<R<Vec<_>>>()?;
            let dyed_color = get_opt_i32(r)?;
            let enchant_glint = match r.u8()? {
                0 => None,
                1 => Some(false),
                2 => Some(true),
                _ => return invalid("glint option"),
            };
            let custom_data_nbt = if r.bool()? { Some(r.blob(b)?) } else { None };
            let extra_components_nbt = get_blobs(r, p, b)?;
            SceneDisplayKind::Item {
                item_id,
                display_transform,
                count,
                item_model,
                custom_model_data_floats,
                custom_model_data_flags,
                custom_model_data_strings,
                custom_model_data_colors,
                dyed_color,
                enchant_glint,
                custom_data_nbt,
                extra_components_nbt,
            }
        }
        2 => SceneDisplayKind::Text {
            text_json: string(r, p, b)?,
            line_width: r.i32()?,
            background: r.i32()?,
            text_opacity: r.u8()?,
            flags: r.u8()?,
        },
        3 => SceneDisplayKind::Interaction {
            width: r.f32()?,
            height: r.f32()?,
            response: r.bool()?,
        },
        _ => return invalid("display kind"),
    })
}
fn floats(e: &DisplaySceneEntity) -> [u32; FLOATS] {
    let t = e.translation;
    let l = e.left_rotation;
    let r = e.right_rotation;
    let s = e.scale;
    [
        t.x,
        t.y,
        t.z,
        l.x,
        l.y,
        l.z,
        l.w,
        r.x,
        r.y,
        r.z,
        r.w,
        s.x,
        s.y,
        s.z,
        e.view_range,
        e.width,
        e.height,
        e.shadow_radius,
        e.shadow_strength,
    ]
    .map(f32::to_bits)
}
fn template_meta(e: &DisplaySceneEntity, p: &Pool) -> R<Vec<u8>> {
    let mut w = W::default();
    put_kind(&mut w, p, &e.kind)?;
    put_opt_i32(&mut w, e.glow_color_override)?;
    w.bool(e.brightness.is_some())?;
    if let Some((b, s)) = e.brightness {
        w.u8(b)?;
        w.u8(s)?;
    }
    w.u8(e.billboard)?;
    w.i32(e.interpolation_duration)?;
    w.i32(e.teleport_duration)?;
    put_strings(&mut w, p, &e.tags)?;
    Ok(w.b)
}
#[derive(Default)]
pub struct DisplayTemplateTable {
    meta: Vec<Vec<u8>>,
    floats: Vec<[u32; FLOATS]>,
    index: BTreeMap<Vec<u8>, u32>,
    bytes: usize,
}
impl DisplayTemplateTable {
    pub fn len(&self) -> usize {
        self.meta.len()
    }
    pub fn is_empty(&self) -> bool {
        self.meta.is_empty()
    }
    fn intern(&mut self, e: &DisplaySceneEntity, p: &Pool) -> R<u32> {
        let meta = template_meta(e, p)?;
        let fs = floats(e);
        cap(plus(meta.len(), FLOATS * 4)?, MAX_STREAM, "template key")?;
        let mut key = meta.clone();
        for f in fs {
            key.extend_from_slice(&f.to_le_bytes());
        }
        if let Some(id) = self.index.get(&key) {
            return Ok(*id);
        }
        cap(plus(self.meta.len(), 1)?, MAX_TEMPLATES, "templates")?;
        self.bytes = cap(
            plus(self.bytes, plus(meta.len(), key.len())?)?,
            MAX_STREAM,
            "template bytes",
        )?;
        let id = u32::try_from(self.meta.len()).map_err(|_| DisplaySceneError::Overflow)?;
        self.index.insert(key, id);
        self.meta.push(meta);
        self.floats.push(fs);
        Ok(id)
    }
}
fn shuffled<const N: usize>(data: &[u8], count: usize, col: usize, row: usize) -> R<[u8; N]> {
    if row >= count {
        return invalid("column row");
    }
    let start = times(times(col, count)?, N)?;
    let mut out = [0; N];
    for (b, x) in out.iter_mut().enumerate() {
        let at = plus(start, plus(times(b, count)?, row)?)?;
        *x = *data.get(at).ok_or(DisplaySceneError::Truncated)?;
    }
    Ok(out)
}
fn shuffled32(data: &[u8], n: usize, c: usize, i: usize) -> R<u32> {
    Ok(u32::from_le_bytes(shuffled(data, n, c, i)?))
}
fn shuffled64(data: &[u8], n: usize, c: usize, i: usize) -> R<u64> {
    Ok(u64::from_le_bytes(shuffled(data, n, c, i)?))
}
fn put_columns32<const N: usize>(w: &mut W, rows: &[[u32; N]]) -> R<()> {
    for c in 0..N {
        let mut raw = Vec::with_capacity(times(rows.len(), 4)?);
        for r in rows {
            raw.extend_from_slice(&r[c].to_le_bytes());
        }
        w.put(&shuffle_checked(&raw, 4, false)?)?;
    }
    Ok(())
}
fn put_columns64<const N: usize>(w: &mut W, rows: &[[u64; N]]) -> R<()> {
    for c in 0..N {
        let mut raw = Vec::with_capacity(times(rows.len(), 8)?);
        for r in rows {
            raw.extend_from_slice(&r[c].to_le_bytes());
        }
        w.put(&shuffle_checked(&raw, 8, false)?)?;
    }
    Ok(())
}

#[derive(Clone)]
struct Template {
    kind: SceneDisplayKind,
    fs: [u32; FLOATS],
    glow: Option<i32>,
    brightness: Option<(u8, u8)>,
    billboard: u8,
    interpolation: i32,
    teleport: i32,
    tags: Vec<String>,
}
impl Template {
    fn entity(
        &self,
        uuid: Option<[u8; 16]>,
        pos: DVec3,
        yaw: f32,
        pitch: f32,
        extra_nbt: Vec<(String, Vec<u8>)>,
    ) -> DisplaySceneEntity {
        let f = self.fs.map(f32::from_bits);
        DisplaySceneEntity {
            uuid,
            kind: self.kind.clone(),
            pos,
            yaw,
            pitch,
            translation: Vec3::new(f[0], f[1], f[2]),
            left_rotation: Quat::from_xyzw(f[3], f[4], f[5], f[6]),
            right_rotation: Quat::from_xyzw(f[7], f[8], f[9], f[10]),
            scale: Vec3::new(f[11], f[12], f[13]),
            view_range: f[14],
            width: f[15],
            height: f[16],
            shadow_radius: f[17],
            shadow_strength: f[18],
            glow_color_override: self.glow,
            brightness: self.brightness,
            billboard: self.billboard,
            interpolation_duration: self.interpolation,
            teleport_duration: self.teleport,
            tags: self.tags.clone(),
            passengers: vec![],
            extra_nbt,
        }
    }
}
#[derive(Clone, Copy)]
struct Dir {
    key: (i32, i32),
    offset: usize,
    len: usize,
}
struct Shared<'a> {
    strings: Vec<&'a str>,
    meta: Vec<&'a [u8]>,
    float_data: &'a [u8],
    dirs: Vec<Dir>,
    macro_offset: usize,
    macro_len: usize,
    payload: &'a [u8],
}
fn as_usize(n: u64) -> R<usize> {
    usize::try_from(n).map_err(|_| DisplaySceneError::Overflow)
}
impl<'a> Shared<'a> {
    fn parse(bytes: &'a [u8]) -> R<Self> {
        cap(bytes.len(), MAX_STREAM, "scene stream")?;
        let mut r = Rd::new(bytes);
        if r.take(MAGIC.len())? != MAGIC {
            return invalid("scene magic");
        }
        let n = r.count(MAX_STRINGS, "string pool")?;
        let mut strings = Vec::with_capacity(n);
        let mut prev = None;
        for _ in 0..n {
            let size = r.count(MAX_STRING_LEN, "string length")?;
            let s = std::str::from_utf8(r.take(size)?).map_err(|_| DisplaySceneError::Utf8)?;
            if prev.is_some_and(|p: &str| p >= s) {
                return invalid("unsorted/duplicate string pool");
            }
            prev = Some(s);
            strings.push(s);
        }
        let n = r.count(MAX_TEMPLATES, "templates")?;
        let mut meta = Vec::with_capacity(n);
        for _ in 0..n {
            let size = r.count(MAX_STREAM, "template metadata")?;
            meta.push(r.take(size)?);
        }
        let float_data = r.take(times(times(n, FLOATS)?, 4)?)?;
        let n = r.count(MAX_BUCKETS, "bucket count")?;
        let dir_bytes = plus(times(n, 24)?, 16)?;
        if r.remaining() < dir_bytes {
            return Err(DisplaySceneError::Truncated);
        }
        let mut dirs = Vec::with_capacity(n);
        let mut cursor = 0usize;
        let mut prev = None;
        for _ in 0..n {
            let key = (r.i32()?, r.i32()?);
            let offset = as_usize(r.u64()?)?;
            let len = as_usize(r.u64()?)?;
            if prev.is_some_and(|p| p >= key) || offset != cursor || len == 0 {
                return invalid("bucket directory order/range");
            }
            cursor = plus(cursor, len)?;
            cap(cursor, MAX_STREAM, "directory range")?;
            prev = Some(key);
            dirs.push(Dir { key, offset, len });
        }
        let macro_offset = as_usize(r.u64()?)?;
        let macro_len = as_usize(r.u64()?)?;
        if macro_offset != cursor
            || macro_len == 0
            || plus(macro_offset, macro_len)? != r.remaining()
        {
            return invalid("macro directory/trailing bytes");
        }
        let payload = r.take(r.remaining())?;
        r.done()?;
        Ok(Self {
            strings,
            meta,
            float_data,
            dirs,
            macro_offset,
            macro_len,
            payload,
        })
    }
    fn block(&self, offset: usize, len: usize) -> R<&'a [u8]> {
        self.payload
            .get(offset..plus(offset, len)?)
            .ok_or(DisplaySceneError::Truncated)
    }
    fn template(&self, id: usize, b: &mut Budget) -> R<(Template, usize)> {
        let old = b.bytes;
        b.add(256)?;
        let mut r = Rd::new(
            self.meta
                .get(id)
                .ok_or(DisplaySceneError::Invalid("template index"))?,
        );
        let kind = get_kind(&mut r, &self.strings, b)?;
        let glow = get_opt_i32(&mut r)?;
        let brightness = if r.bool()? {
            Some((r.u8()?, r.u8()?))
        } else {
            None
        };
        let billboard = r.u8()?;
        let interpolation = r.i32()?;
        let teleport = r.i32()?;
        let tags = get_strings(&mut r, &self.strings, b)?;
        r.done()?;
        let mut fs = [0; FLOATS];
        for (i, x) in fs.iter_mut().enumerate() {
            *x = shuffled32(self.float_data, self.meta.len(), i, id)?;
        }
        Ok((
            Template {
                kind,
                fs,
                glow,
                brightness,
                billboard,
                interpolation,
                teleport,
                tags,
            },
            b.bytes - old,
        ))
    }
}
type TemplateCache = BTreeMap<usize, (Template, usize)>;
fn template_ref<'a>(
    shared: &Shared<'_>,
    cache: &'a mut TemplateCache,
    id: usize,
    b: &mut Budget,
) -> R<&'a Template> {
    if let std::collections::btree_map::Entry::Vacant(entry) = cache.entry(id) {
        let v = shared.template(id, b)?;
        entry.insert(v);
    }
    let (t, cost) = cache
        .get(&id)
        .ok_or(DisplaySceneError::Invalid("template index"))?;
    b.add(*cost)?;
    Ok(t)
}
fn row_refs<'a>(
    roots: impl IntoIterator<Item = &'a DisplaySceneEntity>,
) -> R<(usize, Vec<&'a DisplaySceneEntity>)> {
    let mut n = 0usize;
    let mut rows = Vec::new();
    for root in roots {
        n = plus(n, 1)?;
        cap(n, MAX_ENTITIES, "root count")?;
        walk(root, |e| {
            cap(plus(rows.len(), 1)?, MAX_ENTITIES, "entity rows")?;
            rows.push(e);
            Ok(())
        })?;
    }
    Ok((n, rows))
}
fn decompose(pos: DVec3, anchor: Option<(i32, i32)>) -> (bool, [u64; 3]) {
    if let Some((cx, cz)) = anchor {
        let (ox, oz) = (f64::from(cx) * 16.0, f64::from(cz) * 16.0);
        if pos.x.is_finite() && pos.z.is_finite() {
            let (rx, rz) = (pos.x - ox, pos.z - oz);
            if (ox + rx).to_bits() == pos.x.to_bits() && (oz + rz).to_bits() == pos.z.to_bits() {
                return (false, [rx.to_bits(), pos.y.to_bits(), rz.to_bits()]);
            }
        }
    }
    (true, [pos.x.to_bits(), pos.y.to_bits(), pos.z.to_bits()])
}
fn compose(bits: [u64; 3], abs: bool, anchor: Option<(i32, i32)>) -> R<DVec3> {
    let [x, y, z] = bits.map(f64::from_bits);
    if abs {
        return Ok(DVec3::new(x, y, z));
    }
    let (cx, cz) = anchor.ok_or(DisplaySceneError::Invalid("relative macro position"))?;
    if !x.is_finite() || !z.is_finite() {
        return invalid("nonfinite relative coordinate");
    }
    let (ox, oz) = (f64::from(cx) * 16.0, f64::from(cz) * 16.0);
    let (ax, az) = (ox + x, oz + z);
    if !ax.is_finite()
        || !az.is_finite()
        || (ax - ox).to_bits() != x.to_bits()
        || (az - oz).to_bits() != z.to_bits()
    {
        return invalid("noncanonical relative coordinate");
    }
    Ok(DVec3::new(ax, y, az))
}
fn put_rows<'a>(
    roots: impl IntoIterator<Item = &'a DisplaySceneEntity>,
    anchor: Option<(i32, i32)>,
    pool: &Pool,
    ids: &mut impl Iterator<Item = u32>,
) -> R<Vec<u8>> {
    let (root_count, rows) = row_refs(roots)?;
    let mut w = W::default();
    w.var(root_count)?;
    w.var(rows.len())?;
    let mut pos = Vec::with_capacity(rows.len());
    let mut rot = Vec::with_capacity(rows.len());
    for e in rows {
        let id = ids
            .next()
            .ok_or(DisplaySceneError::Invalid("template row IDs"))?;
        w.var(id as usize)?;
        let (abs, p) = decompose(e.pos, anchor);
        let mut flags = 0u16;
        if e.uuid.is_some() {
            flags |= HAS_UUID;
        }
        if !e.extra_nbt.is_empty() {
            flags |= HAS_EXTRA;
        }
        if abs {
            flags |= EXACT_ABS_POS;
        }
        if !e.passengers.is_empty() {
            flags |= HAS_CHILDREN;
        }
        w.u16(flags)?;
        if let Some(u) = e.uuid {
            w.put(&u)?;
        }
        if flags & HAS_EXTRA != 0 {
            put_blobs(&mut w, pool, &e.extra_nbt)?;
        }
        if flags & HAS_CHILDREN != 0 {
            w.var(cap(e.passengers.len(), MAX_LIST, "children")?)?;
        }
        pos.push(p);
        rot.push([e.yaw.to_bits(), e.pitch.to_bits()]);
    }
    put_columns64(&mut w, &pos)?;
    put_columns32(&mut w, &rot)?;
    Ok(w.b)
}
struct Row {
    template: usize,
    flags: u16,
    uuid: Option<[u8; 16]>,
    extra: Vec<(String, Vec<u8>)>,
    children: usize,
}
struct Columns<'a> {
    pos: &'a [u8],
    rot: &'a [u8],
    n: usize,
    anchor: Option<(i32, i32)>,
}
fn get_node(
    rows: &mut std::vec::IntoIter<Row>,
    at: &mut usize,
    depth: usize,
    cols: &Columns<'_>,
    shared: &Shared<'_>,
    templates: &mut TemplateCache,
    b: &mut Budget,
) -> R<DisplaySceneEntity> {
    cap(depth, MAX_DEPTH, "passenger depth")?;
    let row = rows.next().ok_or(DisplaySceneError::Truncated)?;
    let i = *at;
    *at = plus(i, 1)?;
    let bits = [
        shuffled64(cols.pos, cols.n, 0, i)?,
        shuffled64(cols.pos, cols.n, 1, i)?,
        shuffled64(cols.pos, cols.n, 2, i)?,
    ];
    let pos = compose(bits, row.flags & EXACT_ABS_POS != 0, cols.anchor)?;
    let yaw = f32::from_bits(shuffled32(cols.rot, cols.n, 0, i)?);
    let pitch = f32::from_bits(shuffled32(cols.rot, cols.n, 1, i)?);
    let mut entity = template_ref(shared, templates, row.template, b)?
        .entity(row.uuid, pos, yaw, pitch, row.extra);
    if row.children > rows.len() {
        return invalid("passenger tree row count");
    }
    if row.children != 0 && depth == MAX_DEPTH {
        return Err(DisplaySceneError::Limit("passenger depth"));
    }
    b.add(times(row.children, 384)?)?;
    entity.passengers.reserve(row.children);
    for _ in 0..row.children {
        entity
            .passengers
            .push(get_node(rows, at, depth + 1, cols, shared, templates, b)?);
    }
    Ok(entity)
}
fn get_rows(
    bytes: &[u8],
    anchor: Option<(i32, i32)>,
    shared: &Shared<'_>,
    templates: &mut TemplateCache,
    b: &mut Budget,
) -> R<Vec<DisplaySceneEntity>> {
    let mut r = Rd::new(bytes);
    let roots = r.count(MAX_ENTITIES, "roots")?;
    let n = r.count(MAX_ENTITIES, "rows")?;
    if roots > n || (roots == 0) != (n == 0) {
        return invalid("root/row count");
    }
    // At least template VarInt + flags + 32 column bytes per row.
    if times(n, 35)? > r.remaining() {
        return Err(DisplaySceneError::Truncated);
    }
    b.rows(n)?;
    let mut rows = Vec::with_capacity(n);
    for _ in 0..n {
        let template = r.var()?;
        if template >= shared.meta.len() {
            return invalid("template index");
        }
        let flags = r.u16()?;
        if flags & !KNOWN_FLAGS != 0 {
            return invalid("entity override flags");
        }
        let uuid = if flags & HAS_UUID != 0 {
            Some(r.fixed()?)
        } else {
            None
        };
        let extra = if flags & HAS_EXTRA != 0 {
            let x = get_blobs(&mut r, &shared.strings, b)?;
            if x.is_empty() {
                return invalid("empty extra flag");
            }
            x
        } else {
            vec![]
        };
        let children = if flags & HAS_CHILDREN != 0 {
            let x = r.count(MAX_LIST, "children")?;
            if x == 0 {
                return invalid("empty children flag");
            }
            x
        } else {
            0
        };
        rows.push(Row {
            template,
            flags,
            uuid,
            extra,
            children,
        });
    }
    let pos = r.take(times(n, 24)?)?;
    let rot = r.take(times(n, 8)?)?;
    r.done()?;
    let cols = Columns {
        pos,
        rot,
        n,
        anchor,
    };
    let mut rows = rows.into_iter();
    let mut at = 0;
    let mut out = Vec::with_capacity(roots);
    for _ in 0..roots {
        out.push(get_node(
            &mut rows, &mut at, 1, &cols, shared, templates, b,
        )?);
    }
    if at != n || rows.len() != 0 {
        return invalid("unclaimed passenger rows");
    }
    Ok(out)
}

impl DisplayScene {
    pub fn from_entities(entities: Vec<DisplaySceneEntity>) -> Self {
        let mut scene = Self::default();
        for entity in entities {
            let anchor = live_anchor_chunk(&entity);
            if requires_macro(&entity) || anchor.is_none() {
                scene.macro_displays.push(MacroDisplayRecord {
                    anchor_chunk: anchor.unwrap_or(UNINDEXABLE_ANCHOR),
                    effective_view_blocks: effective_view_blocks(&entity),
                    entity,
                });
            } else if let Some(key) = anchor {
                scene.chunk_buckets.entry(key).or_default().push(entity);
            }
        }
        scene
        // Deliberately retain invalid/deep archive data. encode() rejects
        // structural resource limits; it never silently drops entities.
    }
    fn roots(&self) -> impl Iterator<Item = &DisplaySceneEntity> {
        self.chunk_buckets
            .values()
            .flat_map(|v| v.iter())
            .chain(self.macro_displays.iter().map(|m| &m.entity))
    }
    pub fn total_entity_count(&self) -> usize {
        let mut n = 0usize;
        for root in self.roots() {
            let mut stack = vec![root];
            while let Some(e) = stack.pop() {
                n = n.saturating_add(1);
                stack.extend(e.passengers.iter());
            }
        }
        n
    }
    fn check_partition(&self) -> R<()> {
        cap(self.chunk_buckets.len(), MAX_BUCKETS, "buckets")?;
        cap(self.macro_displays.len(), MAX_ENTITIES, "macros")?;
        for (key, roots) in &self.chunk_buckets {
            if roots.is_empty() {
                return invalid("empty bucket");
            }
            for root in roots {
                if live_anchor_chunk(root) != Some(*key) || requires_macro(root) {
                    return invalid("ordinary bucket anchor/class");
                }
            }
        }
        for m in &self.macro_displays {
            if m.anchor_chunk != live_anchor_chunk(&m.entity).unwrap_or(UNINDEXABLE_ANCHOR)
                || !requires_macro(&m.entity)
                || m.effective_view_blocks.is_nan()
                || m.effective_view_blocks < effective_view_blocks(&m.entity)
            {
                return invalid("macro anchor/radius/class");
            }
        }
        Ok(())
    }
    fn tables(&self) -> R<(Pool, DisplayTemplateTable, Vec<u32>)> {
        let (_, rows) = row_refs(self.roots())?;
        let mut budget = Budget::default();
        budget.rows(rows.len())?;
        let mut set = BTreeSet::new();
        for e in &rows {
            collect_strings(e, &mut set, &mut budget)?;
        }
        cap(budget.bytes, MAX_SOURCE_BYTES, "source expanded headroom")?;
        let strings: Vec<_> = set.into_iter().collect();
        let ids = strings
            .iter()
            .enumerate()
            .map(|(i, s)| (s.clone(), i))
            .collect();
        let pool = Pool { strings, ids };
        let mut table = DisplayTemplateTable::default();
        let mut ids = Vec::with_capacity(rows.len());
        for e in rows {
            ids.push(table.intern(e, &pool)?);
        }
        Ok((pool, table, ids))
    }
    pub fn try_template_count_preview(&self) -> R<usize> {
        Ok(self.tables()?.1.len())
    }
    pub fn template_count_preview(&self) -> usize {
        self.try_template_count_preview().unwrap_or(0)
    }
    pub fn encode(&self) -> R<Vec<u8>> {
        // Bound all rows first (even a malformed tree in manually-built scene).
        let (pool, templates, ids) = self.tables()?;
        self.check_partition()?;
        let mut ids = ids.into_iter();
        let mut blocks = Vec::with_capacity(self.chunk_buckets.len());
        let mut bytes = 0usize;
        for (key, roots) in &self.chunk_buckets {
            let blob = put_rows(roots.iter(), Some(*key), &pool, &mut ids)?;
            bytes = cap(plus(bytes, blob.len())?, MAX_STREAM, "bucket bytes")?;
            blocks.push((*key, blob));
        }
        let mut macros = W::default();
        macros.var(self.macro_displays.len())?;
        for m in &self.macro_displays {
            macros.i32(m.anchor_chunk.0)?;
            macros.i32(m.anchor_chunk.1)?;
            macros.f32(m.effective_view_blocks)?;
        }
        let row_blob = put_rows(
            self.macro_displays.iter().map(|m| &m.entity),
            None,
            &pool,
            &mut ids,
        )?;
        macros.put(&row_blob)?;
        if ids.next().is_some() {
            return invalid("unclaimed template row IDs");
        }
        cap(plus(bytes, macros.b.len())?, MAX_STREAM, "scene payload")?;
        let mut out = W::default();
        out.put(MAGIC)?;
        out.var(pool.strings.len())?;
        for s in &pool.strings {
            out.var(s.len())?;
            out.put(s.as_bytes())?;
        }
        out.var(templates.len())?;
        for m in &templates.meta {
            out.var(m.len())?;
            out.put(m)?;
        }
        put_columns32(&mut out, &templates.floats)?;
        out.var(blocks.len())?;
        let mut offset = 0usize;
        for ((x, z), blob) in &blocks {
            out.i32(*x)?;
            out.i32(*z)?;
            out.u64(offset as u64)?;
            out.u64(blob.len() as u64)?;
            offset = plus(offset, blob.len())?;
        }
        out.u64(offset as u64)?;
        out.u64(macros.b.len() as u64)?;
        for (_, blob) in blocks {
            out.put(&blob)?;
        }
        out.put(&macros.b)?;
        Ok(out.b)
    }
    pub fn decode(bytes: &[u8]) -> R<Self> {
        let shared = Shared::parse(bytes)?;
        let mut cache = TemplateCache::new();
        let mut budget = Budget::default();
        // Full validation also covers unused table entries. Partial decode
        // validates table/directory framing and only selected templates/bucket.
        for i in 0..shared.meta.len() {
            cache.insert(i, shared.template(i, &mut budget)?);
        }
        let mut out = Self::default();
        for d in &shared.dirs {
            let roots = get_rows(
                shared.block(d.offset, d.len)?,
                Some(d.key),
                &shared,
                &mut cache,
                &mut budget,
            )?;
            out.chunk_buckets.insert(d.key, roots);
        }
        let mut mr = Rd::new(shared.block(shared.macro_offset, shared.macro_len)?);
        let n = mr.count(MAX_ENTITIES, "macro count")?;
        if times(n, 12)? > mr.remaining() {
            return Err(DisplaySceneError::Truncated);
        }
        budget.add(times(n, 16)?)?;
        let mut meta = Vec::with_capacity(n);
        for _ in 0..n {
            meta.push(((mr.i32()?, mr.i32()?), mr.f32()?));
        }
        let roots = get_rows(
            mr.take(mr.remaining())?,
            None,
            &shared,
            &mut cache,
            &mut budget,
        )?;
        mr.done()?;
        if roots.len() != n {
            return invalid("macro count mismatch");
        }
        out.macro_displays = meta
            .into_iter()
            .zip(roots)
            .map(
                |((anchor_chunk, effective_view_blocks), entity)| MacroDisplayRecord {
                    anchor_chunk,
                    effective_view_blocks,
                    entity,
                },
            )
            .collect();
        out.check_partition()?;
        Ok(out)
    }
    /// Parse shared pool/table directories and exactly one ordinary bucket.
    /// No other bucket or macro entity is decoded. Physical disk seeking
    /// requires raw stream bytes or an independently seekable outer codec.
    pub fn decode_chunk_bucket_only(bytes: &[u8], cx: i32, cz: i32) -> R<Vec<DisplaySceneEntity>> {
        let shared = Shared::parse(bytes)?;
        let key = (cx, cz);
        let Ok(i) = shared.dirs.binary_search_by_key(&key, |d| d.key) else {
            return Ok(vec![]);
        };
        let d = shared.dirs[i];
        let roots = get_rows(
            shared.block(d.offset, d.len)?,
            Some(key),
            &shared,
            &mut TemplateCache::new(),
            &mut Budget::default(),
        )?;
        if roots.is_empty() {
            return invalid("empty bucket");
        }
        for root in &roots {
            if live_anchor_chunk(root) != Some(key) || requires_macro(root) {
                return invalid("ordinary bucket anchor/class");
            }
        }
        Ok(roots)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn block(pos: DVec3) -> DisplaySceneEntity {
        DisplaySceneEntity {
            uuid: None,
            kind: SceneDisplayKind::Block {
                block_state: "minecraft:stone".into(),
                properties: vec![],
            },
            pos,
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
            shadow_strength: 0.0,
            glow_color_override: None,
            brightness: None,
            billboard: 0,
            interpolation_duration: 0,
            teleport_duration: 0,
            tags: vec![],
            passengers: vec![],
            extra_nbt: vec![],
        }
    }
    fn root(s: &DisplayScene) -> &DisplaySceneEntity {
        s.roots().next().unwrap()
    }
    fn round(s: &DisplayScene) -> DisplayScene {
        let b = s.encode().unwrap();
        let d = DisplayScene::decode(&b).unwrap();
        assert_eq!(d.encode().unwrap(), b);
        d
    }
    #[test]
    fn exact_ieee_bits() {
        let mut e = block(DVec3::new(4194304.0625, -0.0, -0.0));
        e.yaw = -0.0;
        e.pitch = f32::from_bits(1);
        e.translation = Vec3::new(f32::from_bits(0x80000000), 0.0625, -0.125);
        e.scale = Vec3::new(f32::from_bits(1), 0.5, -0.0);
        e.left_rotation = Quat::from_xyzw(0.1, -0.0, 0.3, 0.7);
        e.right_rotation = Quat::from_xyzw(-0.2, 0.7, f32::from_bits(3), 0.9);
        let s = DisplayScene::from_entities(vec![e.clone()]);
        let d = round(&s);
        let v = root(&d);
        assert_eq!(
            v.pos.to_array().map(f64::to_bits),
            e.pos.to_array().map(f64::to_bits)
        );
        assert_eq!(floats(v), floats(&e));
        assert_eq!(v.yaw.to_bits(), e.yaw.to_bits());
        assert_eq!(v.pitch.to_bits(), e.pitch.to_bits());
    }
    #[test]
    fn signed_zero_position_fallback() {
        let p = DVec3::new(-0.0, 0.0, -0.0);
        let (abs, b) = decompose(p, Some((0, 0)));
        assert!(abs);
        assert_eq!(
            compose(b, abs, Some((0, 0)))
                .unwrap()
                .to_array()
                .map(f64::to_bits),
            p.to_array().map(f64::to_bits)
        );
    }
    #[test]
    fn nan_archive_not_live() {
        let mut e = block(DVec3::new(f64::from_bits(0x7ff8_0000_0000_4321), 64.0, 0.0));
        e.yaw = f32::from_bits(0x7fc01234);
        e.shadow_strength = f32::INFINITY;
        let s = DisplayScene::from_entities(vec![e]);
        assert_eq!(s.macro_displays[0].anchor_chunk, UNINDEXABLE_ANCHOR);
        assert!(s.macro_displays[0].effective_view_blocks.is_infinite());
        let d = round(&s);
        let v = root(&d);
        assert_eq!(v.pos.x.to_bits(), 0x7ff8_0000_0000_4321);
        assert_eq!(v.yaw.to_bits(), 0x7fc01234);
        assert!(validate_live(v).is_err());
    }
    #[test]
    fn item_passengers_and_unknown_bytes() {
        let mut e = block(DVec3::new(0.0, 64.0, 0.0));
        e.uuid = Some([0xAB; 16]);
        e.tags = vec!["tag".into(), "tag".into()];
        e.extra_nbt = vec![
            ("unknown".into(), vec![0, 255, 7]),
            ("unknown".into(), vec![42]),
        ];
        e.kind = SceneDisplayKind::Item {
            item_id: "minecraft:stick".into(),
            display_transform: 255,
            count: -3,
            item_model: Some("custom:model".into()),
            custom_model_data_floats: vec![f32::from_bits(0x7fa12345), -0.0],
            custom_model_data_flags: vec![true, false],
            custom_model_data_strings: vec!["str".into(), "str".into()],
            custom_model_data_colors: vec![-1, 42],
            dyed_color: Some(-1),
            enchant_glint: Some(false),
            custom_data_nbt: Some(vec![10, 0, 128, 0]),
            extra_components_nbt: vec![
                ("custom:opaque".into(), vec![255, 1, 0, 0]),
                ("custom:opaque".into(), vec![]),
            ],
        };
        let mut child = block(DVec3::new(3.0, 65.0, 4.0));
        let mut grand = block(DVec3::new(5.0, 66.0, 6.0));
        grand.kind = SceneDisplayKind::Text {
            text_json: "{\"text\":\"\\u0061\"}".into(),
            line_width: 100,
            background: -1,
            text_opacity: 255,
            flags: 7,
        };
        child.passengers.push(grand);
        e.passengers.push(child);
        let s = DisplayScene::from_entities(vec![e]);
        assert_eq!(s.total_entity_count(), 3);
        let d = round(&s);
        let v = root(&d);
        assert_eq!(v.uuid, Some([0xAB; 16]));
        assert_eq!(v.tags, vec!["tag", "tag"]);
        assert_eq!(v.extra_nbt[0].1, vec![0, 255, 7]);
        assert_eq!(v.passengers[0].passengers.len(), 1);
        let SceneDisplayKind::Item {
            custom_model_data_floats,
            extra_components_nbt,
            custom_data_nbt,
            ..
        } = &v.kind
        else {
            panic!("item")
        };
        assert_eq!(custom_model_data_floats[0].to_bits(), 0x7fa12345);
        assert_eq!(extra_components_nbt[0].1, vec![255, 1, 0, 0]);
        assert_eq!(custom_data_nbt.as_deref(), Some(&[10, 0, 128, 0][..]));
    }
    #[test]
    fn repeated_template_and_compression_fixture() {
        let roots = (0..500)
            .map(|i| block(DVec3::new(f64::from(i % 16), 64.0, f64::from(i / 16 % 16))))
            .collect();
        let s = DisplayScene::from_entities(roots);
        assert_eq!(s.template_count_preview(), 1);
        assert_eq!(round(&s).total_entity_count(), 500);
        let b = s.encode().unwrap();
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&b).unwrap();
        // Synthetic fixture assertion only; not a production ratio benchmark.
        assert!(z.finish().unwrap().len() * 4 < b.len());
    }
    #[test]
    fn template_bit_identity() {
        let mut a = block(DVec3::ZERO);
        a.scale.x = f32::from_bits(0x7fc00001);
        let mut b = a.clone();
        b.pos.x = 1.0;
        let mut c = a.clone();
        c.scale.x = f32::from_bits(0x7fc00002);
        let mut d = block(DVec3::ZERO);
        d.translation.x = -0.0;
        let e = block(DVec3::ZERO);
        let s = DisplayScene::from_entities(vec![a, b, c, d, e]);
        assert_eq!(s.template_count_preview(), 4);
        round(&s);
    }
    #[test]
    fn macro_partition_recursive() {
        let ordinary = block(DVec3::ZERO);
        let mut a = ordinary.clone();
        a.view_range = 8.0;
        let mut b = ordinary.clone();
        let mut child = block(DVec3::new(100.0, 0.0, 0.0));
        child.scale.x = 32.0;
        b.passengers.push(child);
        let s = DisplayScene::from_entities(vec![ordinary, a, b]);
        assert_eq!(s.chunk_buckets[&(0, 0)].len(), 1);
        assert_eq!(s.macro_displays.len(), 2);
        assert!(s.macro_displays[1].effective_view_blocks > 100.0);
        round(&s);
    }
    #[test]
    fn negative_chunks() {
        let s = DisplayScene::from_entities(vec![block(DVec3::new(-0.01, 0.0, -16.01))]);
        assert!(s.chunk_buckets.contains_key(&(-1, -2)));
        round(&s);
    }
    #[test]
    fn partial_does_not_decode_other_bucket() {
        let s = DisplayScene::from_entities(vec![
            block(DVec3::ZERO),
            block(DVec3::new(32.0, 0.0, 0.0)),
        ]);
        let mut b = s.encode().unwrap();
        let offset = {
            let shared = Shared::parse(&b).unwrap();
            let payload = shared.payload.as_ptr() as usize - b.as_ptr() as usize;
            payload + shared.dirs[1].offset
        };
        b[offset] = 0xff; // corrupt only the second body, not shared directory
        assert_eq!(
            DisplayScene::decode_chunk_bucket_only(&b, 0, 0)
                .unwrap()
                .len(),
            1
        );
        assert!(DisplayScene::decode(&b).is_err());
        assert!(DisplayScene::decode_chunk_bucket_only(&b, 2, 0).is_err());
    }
    #[test]
    fn absent_bucket() {
        let s = DisplayScene::from_entities(vec![block(DVec3::ZERO)]);
        assert!(
            DisplayScene::decode_chunk_bucket_only(&s.encode().unwrap(), 9, 9)
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn shuffle_inverse() {
        let b: Vec<u8> = (0..80).collect();
        for size in [1, 2, 4, 8, 16] {
            assert_eq!(byte_unshuffle(&byte_shuffle(&b, size), size).unwrap(), b);
        }
        assert!(byte_unshuffle(&[1, 2, 3], 2).is_err());
        assert!(byte_unshuffle(&[], 0).is_err());
    }
    #[test]
    fn malformed_header_and_trailing() {
        let s = DisplayScene::from_entities(vec![block(DVec3::ZERO)]);
        let b = s.encode().unwrap();
        for n in [0, 7, b.len() - 1] {
            assert!(DisplayScene::decode(&b[..n]).is_err());
        }
        let mut bad = b.clone();
        bad[0] ^= 1;
        assert!(DisplayScene::decode(&bad).is_err());
        let mut trailing = b;
        trailing.push(0);
        assert!(DisplayScene::decode(&trailing).is_err());
    }
    #[test]
    fn excessive_depth() {
        let mut e = block(DVec3::ZERO);
        for _ in 0..17 {
            let mut next = block(DVec3::ZERO);
            next.passengers.push(e);
            e = next;
        }
        let s = DisplayScene::from_entities(vec![e]);
        assert_eq!(s.total_entity_count(), 18);
        assert!(matches!(s.encode(), Err(DisplaySceneError::Limit(_))));
    }
    #[test]
    fn invalid_string_index() {
        let mut b = DisplayScene::from_entities(vec![block(DVec3::ZERO)])
            .encode()
            .unwrap();
        let offset = {
            let shared = Shared::parse(&b).unwrap();
            shared.meta[0].as_ptr() as usize - b.as_ptr() as usize
        };
        b[offset + 1] = 127;
        assert!(DisplayScene::decode(&b).is_err());
    }
    #[test]
    fn huge_unindexable_archive() {
        let e = block(DVec3::new(f64::MAX, 0.0, -f64::MAX));
        let s = DisplayScene::from_entities(vec![e]);
        assert_eq!(s.macro_displays.len(), 1);
        let d = round(&s);
        assert_eq!(root(&d).pos.x.to_bits(), f64::MAX.to_bits());
    }
}
