#![forbid(unsafe_code)]
//! MC 26.3 nested codec composition, ONLY current attached javap evidence.
//! "Untruncated" is not true for all excerpts: KnownLinkType stops at 96,
//! Difficulty before BY_ID/STREAM_CODEC completion, MerchantOffer reader
//! stops mid-invoke at 110 and static/writer missing. Cookie readers,
//! invokedynamic bootstrap targets and transitive helper bodies also absent.
//! Proven: StoreCookie writer Identifier→byteArray(5120); CookieResponse
//! writer Identifier→writeNullable(same codec); full ServerLinks list/
//! either/entry codec composition; ItemCost Item.STREAM_CODEC→VAR_INT→
//! ExactPredicate, optional operation unidentified; Merchant createFromStream
//! order cost/stack/optional cost/bool/4 ints/float/int; MapDecoration type/
//! BYTE×3/optional Component; PositionMoveRotation Vec3×2/FLOAT×2;
//! ServerData trusted context-free Component→BYTE_ARRAY.apply(unknown op).
//! No invented helper internals, registry offsets, nullable/either/list
//! discriminants, DCP/Component/Vec3 payloads or unavailable enum wire widths.
//! For named/direct primitive operations use canonical Minecraft signed VarInt
//! and standard Java BE byte/int/float/bool, gated by native binding of exact
//! actual primitive/stream declaration. No independent transitive proof or
//! complete 1:1 parity from these excerpts. Native leaf codec required.
use std::fmt;
const PROTOCOL: i32 = 777;
pub const MAX_COOKIE_BYTES: usize = 5120; // explicit sipush in attachment
const MAX_LEAF_BYTES: usize = 256 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024;
const MAX_LINKS: usize = 256;
const MAX_LINK_TEXT: usize = 8192;
const MAX_WORK: usize = 4 * 1024 * 1024;
const MAX_NODES: usize = 4096;
const MAX_DEPTH: usize = 32;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Schema {
    StoreCookie,
    CookieResponse,
    ServerLinks,
    MerchantOffer,
    ItemCost,
    MapDecoration,
    Difficulty,
    PositionMoveRotation,
    ServerData,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeafKind {
    Identifier,
    CookieArray5120,
    NullableCookie5120,
    LinkListCount,
    LinkEither,
    LinkUtf8,
    ItemHolder,
    ExactPredicate,
    MerchantResultStream,
    OptionalItemCost,
    MapDecorationType,
    OptionalComponent,
    Difficulty,
    Vec3,
    ContextFreeTrustedComponent,
    ServerDataArrayOperation,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    MissingEvidence(Schema),
    Invalid,
    Limit,
    Truncated,
    Trailing,
    WrongLeaf,
    Stale,
    Denied,
}
pub type Result<T> = std::result::Result<T, Error>;
fn check(ok: bool, e: Error) -> Result<()> {
    if ok { Ok(()) } else { Err(e) }
}
fn max(n: usize, m: usize) -> Result<()> {
    check(n <= m, Error::Limit)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Context {
    pub protocol: i32,
    pub connection: u64,
    pub generation: u64,
    pub registry_identity: u64,
    pub registry_epoch: u64,
    pub registry_revision: u64,
    pub auth_epoch: u64,
}
impl Context {
    fn valid(self) -> bool {
        self.protocol == PROTOCOL
            && self.connection > 0
            && self.generation > 0
            && self.registry_identity > 0
            && self.registry_epoch > 0
            && self.auth_epoch > 0
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub schema: Schema,
    pub context: Context,
    pub codec_revision: [u8; 32],
}
impl Stamp {
    fn validate(self, k: Schema, c: Context) -> Result<()> {
        check(
            c.valid()
                && self.schema == k
                && self.context == c
                && self.codec_revision.iter().any(|x| *x != 0),
            Error::Stale,
        )
    }
}
/// Semantic constructor IDs are proved, STREAM_CODEC width is NOT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Difficulty {
    Peaceful,
    Easy,
    Normal,
    Hard,
}
impl Difficulty {
    pub const fn constructor_id(self) -> i32 {
        match self {
            Self::Peaceful => 0,
            Self::Easy => 1,
            Self::Normal => 2,
            Self::Hard => 3,
        }
    }
    pub fn from_constructor_id(v: i32) -> Result<Self> {
        match v {
            0 => Ok(Self::Peaceful),
            1 => Ok(Self::Easy),
            2 => Ok(Self::Normal),
            3 => Ok(Self::Hard),
            _ => Err(Error::Invalid),
        }
    }
}
/// Only constructor prefix shown, NOT full enum registry or wire mapping.
pub fn known_link_shown_name(id: i32) -> Option<&'static str> {
    match id {
        0 => Some("report_bug"),
        1 => Some("community_guidelines"),
        2 => Some("support"),
        3 => Some("status"),
        4 => Some("feedback"),
        5 => Some("community"),
        _ => None,
    }
}
#[derive(Clone, PartialEq)]
pub enum Meaning {
    Identifier(String),
    Bytes(Vec<u8>),
    NullableBytes(Option<Vec<u8>>),
    Count(usize),
    KnownLink(i32),
    CustomLink,
    LinkText(String),
    RegistryIdentity(String),
    ExactPredicate,
    NonEmptyStack,
    OptionalCost { present: bool },
    OptionalComponent { present: bool },
    Difficulty(Difficulty),
    Vec3([f64; 3]),
    TrustedComponent,
    TransformedArray,
}
// Don't log cookie values, untrusted link strings or arbitrary component data.
impl fmt::Debug for Meaning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Meaning(<redacted>)")
    }
}
fn resource(s: &str) -> bool {
    let Some((n, p)) = s.split_once(':') else {
        return false;
    };
    !n.is_empty()
        && !p.is_empty()
        && s.len() <= 256
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b))
        && p.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_./-".contains(&b))
}
impl Meaning {
    fn validate(&self, k: LeafKind) -> Result<()> {
        match (k, self) {
            (LeafKind::Identifier, Self::Identifier(s))
            | (LeafKind::ItemHolder | LeafKind::MapDecorationType, Self::RegistryIdentity(s)) => {
                check(resource(s), Error::Invalid)
            }
            (LeafKind::CookieArray5120, Self::Bytes(b)) => max(b.len(), MAX_COOKIE_BYTES),
            (LeafKind::NullableCookie5120, Self::NullableBytes(b)) => {
                max(b.as_ref().map_or(0, Vec::len), MAX_COOKIE_BYTES)
            }
            (LeafKind::LinkListCount, Self::Count(n)) => max(*n, MAX_LINKS),
            (LeafKind::LinkEither, Self::KnownLink(id)) => check(*id >= 0, Error::Invalid), // actual enum validity native
            (LeafKind::LinkEither, Self::CustomLink) => Ok(()),
            (LeafKind::LinkUtf8, Self::LinkText(s)) => max(s.len(), MAX_LINK_TEXT), // no URL fetch/normalization
            (LeafKind::ExactPredicate, Self::ExactPredicate)
            | (LeafKind::MerchantResultStream, Self::NonEmptyStack)
            | (LeafKind::OptionalItemCost, Self::OptionalCost { .. })
            | (LeafKind::OptionalComponent, Self::OptionalComponent { .. })
            | (LeafKind::Difficulty, Self::Difficulty(_))
            | (LeafKind::ContextFreeTrustedComponent, Self::TrustedComponent)
            | (LeafKind::ServerDataArrayOperation, Self::TransformedArray) => Ok(()),
            (LeafKind::Vec3, Self::Vec3(v)) => {
                check(v.iter().all(|x| x.is_finite()), Error::Invalid)
            }
            _ => Err(Error::WrongLeaf),
        }
    }
}
pub struct Cursor<'a> {
    input: &'a [u8],
    pos: usize,
    work: usize,
    nodes: usize,
    depth: usize,
    fault: bool,
}
impl<'a> Cursor<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self {
            input,
            pos: 0,
            work: 0,
            nodes: 0,
            depth: 0,
            fault: false,
        }
    }
    pub fn remaining(&self) -> usize {
        self.input.len() - self.pos
    }
    fn guard(&mut self, ok: bool, e: Error) -> Result<()> {
        if !ok {
            self.fault = true;
            Err(e)
        } else if self.fault {
            Err(Error::Invalid)
        } else {
            Ok(())
        }
    }
    /// Native leaf must precharge every count/byte/node before allocation.
    pub fn charge(&mut self, n: usize) -> Result<()> {
        let Some(v) = self.work.checked_add(n.max(1)) else {
            self.fault = true;
            return Err(Error::Limit);
        };
        self.guard(v <= MAX_WORK, Error::Limit)?;
        self.work = v;
        Ok(())
    }
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        self.charge(n)?;
        let Some(end) = self.pos.checked_add(n) else {
            self.fault = true;
            return Err(Error::Limit);
        };
        self.guard(end <= self.input.len(), Error::Truncated)?;
        let r = &self.input[self.pos..end];
        self.pos = end;
        Ok(r)
    }
    pub fn node<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.guard(
            self.depth < MAX_DEPTH && self.nodes < MAX_NODES,
            Error::Limit,
        )?;
        self.depth += 1;
        self.nodes += 1;
        let r = f(self);
        self.depth -= 1;
        if r.is_err() {
            self.fault = true;
        }
        r
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn boolean(&mut self) -> Result<bool> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => {
                self.fault = true;
                Err(Error::Invalid)
            }
        }
    }
    fn i32(&mut self) -> Result<i32> {
        let b = self.take(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn f32(&mut self) -> Result<f32> {
        let f = f32::from_bits(self.i32()? as u32);
        self.guard(f.is_finite(), Error::Invalid)?;
        Ok(f)
    }
    fn vi(&mut self) -> Result<i32> {
        let mut n = 0u32;
        for i in 0..5 {
            let b = self.byte()?;
            self.guard(i != 4 || b & 0xf0 == 0, Error::Invalid)?;
            n |= u32::from(b & 127) << (i * 7);
            if b & 128 == 0 {
                return Ok(n as i32);
            }
        }
        self.fault = true;
        Err(Error::Invalid)
    }
}
fn put_vi(w: &mut Vec<u8>, v: i32) {
    let mut n = v as u32;
    while n & !127 != 0 {
        w.push(((n & 127) | 128) as u8);
        n >>= 7;
    }
    w.push(n as u8);
}
fn put_i32(w: &mut Vec<u8>, v: i32) {
    w.extend_from_slice(&v.to_be_bytes());
}
fn put_f32(w: &mut Vec<u8>, v: f32) -> Result<()> {
    check(v.is_finite(), Error::Invalid)?;
    w.extend_from_slice(&v.to_bits().to_be_bytes());
    Ok(())
}
/// Native authenticates the exact connection/registry/auth epoch and binds
/// actual missing codec declarations (including top-level writer/reader
/// bootstrap equivalence) to this stamp. Decode exactly ONE leaf within
/// bounded cursor, resolving real registry IDs, recursively validating
/// ItemStack/DCP/Component and enforcing preallocation/recursion budgets.
/// Missing leaf => error, no skip/opaque fallback inferred from composites.
/// Native must enforce cookie payload <=5120 BEFORE allocation, link count
/// <=256 and local link text <=8192 B, plus exact component/registry limits.
/// LinkListCount is allowed only if native verifies list header is a count.
/// Strict canonical bool/VarInt and finite float guards are local policies.
pub trait NativeCodecA {
    fn bind(&self, schema: Schema, context: Context) -> Result<Stamp>;
    fn decode_leaf(&self, stamp: &Stamp, k: LeafKind, input: &mut Cursor<'_>) -> Result<Meaning>;
    fn validate_leaf(&self, stamp: &Stamp, k: LeafKind, value: &Meaning) -> Result<()>;
}
pub struct MissingCodec;
impl NativeCodecA for MissingCodec {
    fn bind(&self, k: Schema, _: Context) -> Result<Stamp> {
        Err(Error::MissingEvidence(k))
    }
    fn decode_leaf(&self, s: &Stamp, _: LeafKind, _: &mut Cursor<'_>) -> Result<Meaning> {
        Err(Error::MissingEvidence(s.schema))
    }
    fn validate_leaf(&self, s: &Stamp, _: LeafKind, _: &Meaning) -> Result<()> {
        Err(Error::MissingEvidence(s.schema))
    }
}
fn bind(c: &dyn NativeCodecA, kind: Schema, ctx: Context) -> Result<Stamp> {
    check(ctx.valid(), Error::Stale)?;
    let s = c.bind(kind, ctx)?;
    s.validate(kind, ctx)?;
    Ok(s)
}
#[derive(Clone, PartialEq)]
pub struct LeafWire {
    stamp: Stamp,
    kind: LeafKind,
    meaning: Meaning,
    wire: Vec<u8>,
}
impl fmt::Debug for LeafWire {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LeafWire")
            .field("kind", &self.kind)
            .field("bytes", &self.wire.len())
            .finish()
    }
}
impl LeafWire {
    pub fn meaning(&self) -> &Meaning {
        &self.meaning
    }
    fn read(s: &Stamp, k: LeafKind, r: &mut Cursor<'_>, c: &dyn NativeCodecA) -> Result<Self> {
        let original = r.input;
        let remaining = &original[r.pos..];
        let mut sub = Cursor::new(&remaining[..remaining.len().min(MAX_LEAF_BYTES)]);
        let v = c.decode_leaf(s, k, &mut sub)?;
        check(!sub.fault && sub.depth == 0 && sub.pos > 0, Error::Invalid)?;
        v.validate(k)?;
        c.validate_leaf(s, k, &v)?;
        r.charge(sub.work)?;
        let nodes = r.nodes.checked_add(sub.nodes).ok_or(Error::Limit)?;
        r.guard(nodes <= MAX_NODES, Error::Limit)?;
        r.nodes = nodes;
        let wire = r.take(sub.pos)?.to_vec();
        Ok(Self {
            stamp: *s,
            kind: k,
            meaning: v,
            wire,
        })
    }
    pub fn from_native_encoded(
        schema: Schema,
        k: LeafKind,
        context: Context,
        wire: &[u8],
        c: &dyn NativeCodecA,
    ) -> Result<Self> {
        max(wire.len(), MAX_LEAF_BYTES)?;
        let s = bind(c, schema, context)?;
        let mut r = Cursor::new(wire);
        let v = Self::read(&s, k, &mut r, c)?;
        check(r.remaining() == 0, Error::Trailing)?;
        check(bind(c, schema, context)? == s, Error::Stale)?;
        Ok(v)
    }
    fn write(&self, s: &Stamp, k: LeafKind, w: &mut Vec<u8>, c: &dyn NativeCodecA) -> Result<()> {
        check(self.kind == k, Error::WrongLeaf)?;
        check(self.stamp == *s, Error::Stale)?;
        let v = Self::from_native_encoded(s.schema, k, s.context, &self.wire, c)?;
        check(v == *self, Error::Stale)?;
        max(
            w.len().checked_add(self.wire.len()).ok_or(Error::Limit)?,
            MAX_BODY_BYTES,
        )?;
        w.extend_from_slice(&self.wire);
        Ok(())
    }
}
trait Body: Sized {
    fn read(s: &Stamp, r: &mut Cursor<'_>, c: &dyn NativeCodecA) -> Result<Self>;
    fn write(&self, s: &Stamp, w: &mut Vec<u8>, c: &dyn NativeCodecA) -> Result<()>;
}
macro_rules! body {
    ($t:ty,$schema:ident) => {
        impl $t {
            pub const SCHEMA: Schema = Schema::$schema;
            pub fn decode(_input: &mut &[u8]) -> Result<Self> {
                Err(Error::MissingEvidence(Self::SCHEMA))
            }
            pub fn decode_with(
                input: &mut &[u8],
                ctx: Context,
                c: &dyn NativeCodecA,
            ) -> Result<Self> {
                let s = bind(c, Self::SCHEMA, ctx)?;
                let original = *input;
                let mut r = Cursor::new(&original[..original.len().min(MAX_BODY_BYTES)]);
                let a = <Self as Body>::read(&s, &mut r, c)?;
                check(!r.fault && r.pos > 0, Error::Invalid)?;
                check(bind(c, Self::SCHEMA, ctx)? == s, Error::Stale)?;
                *input = &original[r.pos..];
                Ok(a)
            }
            pub fn decode_exact(input: &[u8], ctx: Context, c: &dyn NativeCodecA) -> Result<Self> {
                max(input.len(), MAX_BODY_BYTES)?;
                let mut r = input;
                let a = Self::decode_with(&mut r, ctx, c)?;
                check(r.is_empty(), Error::Trailing)?;
                Ok(a)
            }
            pub fn encode(
                &self,
                out: &mut Vec<u8>,
                ctx: Context,
                c: &dyn NativeCodecA,
            ) -> Result<()> {
                let s = bind(c, Self::SCHEMA, ctx)?;
                let mut w = Vec::new();
                <Self as Body>::write(self, &s, &mut w, c)?;
                check(bind(c, Self::SCHEMA, ctx)? == s, Error::Stale)?;
                max(
                    out.len().checked_add(w.len()).ok_or(Error::Limit)?,
                    MAX_BODY_BYTES,
                )?;
                out.extend_from_slice(&w);
                Ok(())
            }
        }
    };
}
/// StoreCookie writer uses Identifier + byteArray(5120). No inferred
/// byte-array length prefix; native codec must establish exact helper.
#[derive(Clone, Debug, PartialEq)]
pub struct StoreCookiePayload {
    pub key: LeafWire,
    pub payload: LeafWire,
}
impl Body for StoreCookiePayload {
    fn read(s: &Stamp, r: &mut Cursor<'_>, c: &dyn NativeCodecA) -> Result<Self> {
        Ok(Self {
            key: LeafWire::read(s, LeafKind::Identifier, r, c)?,
            payload: LeafWire::read(s, LeafKind::CookieArray5120, r, c)?,
        })
    }
    fn write(&self, s: &Stamp, w: &mut Vec<u8>, c: &dyn NativeCodecA) -> Result<()> {
        self.key.write(s, LeafKind::Identifier, w, c)?;
        self.payload.write(s, LeafKind::CookieArray5120, w, c)
    }
}
body!(StoreCookiePayload, StoreCookie);
/// writeNullable(same PAYLOAD_STREAM_CODEC) != guessed BOOL+bytes. Preserve
/// None versus Some(empty) from verified native nullable helper.
#[derive(Clone, Debug, PartialEq)]
pub struct CookieResponsePayload {
    pub key: LeafWire,
    pub payload: LeafWire,
}
impl Body for CookieResponsePayload {
    fn read(s: &Stamp, r: &mut Cursor<'_>, c: &dyn NativeCodecA) -> Result<Self> {
        Ok(Self {
            key: LeafWire::read(s, LeafKind::Identifier, r, c)?,
            payload: LeafWire::read(s, LeafKind::NullableCookie5120, r, c)?,
        })
    }
    fn write(&self, s: &Stamp, w: &mut Vec<u8>, c: &dyn NativeCodecA) -> Result<()> {
        self.key.write(s, LeafKind::Identifier, w, c)?;
        self.payload.write(s, LeafKind::NullableCookie5120, w, c)
    }
}
body!(CookieResponsePayload, CookieResponse);
/// STATIC list of composite either(KnownLinkType, context-free Component) +
/// STRING_UTF8. No inferred list/Either discriminants or complete enum table.
#[derive(Clone, Debug, PartialEq)]
pub struct UntrustedLink {
    pub link_type: LeafWire,
    pub link: LeafWire,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ServerLinksUntrusted {
    pub list_count: LeafWire,
    pub entries: Vec<UntrustedLink>,
}
fn list_count(c: &LeafWire) -> Result<usize> {
    match c.meaning() {
        Meaning::Count(n) => Ok(*n),
        // These are distinct native leaf meanings, not list-length fields.
        // Keep each variant explicit so adding a new leaf never silently
        // changes the server-links allocation contract.
        Meaning::Identifier(_) => Err(Error::WrongLeaf),
        Meaning::Bytes(_) => Err(Error::WrongLeaf),
        Meaning::NullableBytes(_) => Err(Error::WrongLeaf),
        Meaning::KnownLink(_) => Err(Error::WrongLeaf),
        Meaning::CustomLink => Err(Error::WrongLeaf),
        Meaning::LinkText(_) => Err(Error::WrongLeaf),
        Meaning::RegistryIdentity(_) => Err(Error::WrongLeaf),
        Meaning::ExactPredicate => Err(Error::WrongLeaf),
        Meaning::NonEmptyStack => Err(Error::WrongLeaf),
        Meaning::OptionalCost { .. } => Err(Error::WrongLeaf),
        Meaning::OptionalComponent { .. } => Err(Error::WrongLeaf),
        Meaning::Difficulty(_) => Err(Error::WrongLeaf),
        Meaning::Vec3(_) => Err(Error::WrongLeaf),
        Meaning::TrustedComponent => Err(Error::WrongLeaf),
        Meaning::TransformedArray => Err(Error::WrongLeaf),
    }
}
impl Body for ServerLinksUntrusted {
    fn read(s: &Stamp, r: &mut Cursor<'_>, c: &dyn NativeCodecA) -> Result<Self> {
        let count_leaf = LeafWire::read(s, LeafKind::LinkListCount, r, c)?;
        let n = list_count(&count_leaf)?;
        max(n, MAX_LINKS)?;
        r.charge(n)?;
        let mut entries = Vec::with_capacity(n);
        for _ in 0..n {
            entries.push(UntrustedLink {
                link_type: LeafWire::read(s, LeafKind::LinkEither, r, c)?,
                link: LeafWire::read(s, LeafKind::LinkUtf8, r, c)?,
            });
        }
        Ok(Self {
            list_count: count_leaf,
            entries,
        })
    }
    fn write(&self, s: &Stamp, w: &mut Vec<u8>, c: &dyn NativeCodecA) -> Result<()> {
        max(self.entries.len(), MAX_LINKS)?;
        check(
            list_count(&self.list_count)? == self.entries.len(),
            Error::Invalid,
        )?;
        self.list_count.write(s, LeafKind::LinkListCount, w, c)?;
        for e in &self.entries {
            e.link_type.write(s, LeafKind::LinkEither, w, c)?;
            e.link.write(s, LeafKind::LinkUtf8, w, c)?;
        }
        Ok(())
    }
}
body!(ServerLinksUntrusted, ServerLinks);
/// STATIC Item.STREAM_CODEC, VAR_INT count, DataComponentExactPredicate.
/// Item holder and unframed predicate require their actual native codec.
/// Positive count is conservative logical rule (persistent CODEC positive).
#[derive(Clone, Debug, PartialEq)]
pub struct ItemCostWire {
    pub item: LeafWire,
    pub count: i32,
    pub expected_components: LeafWire,
}
impl Body for ItemCostWire {
    fn read(s: &Stamp, r: &mut Cursor<'_>, c: &dyn NativeCodecA) -> Result<Self> {
        let item = LeafWire::read(s, LeafKind::ItemHolder, r, c)?;
        let count = r.vi()?;
        check(count > 0, Error::Invalid)?;
        Ok(Self {
            item,
            count,
            expected_components: LeafWire::read(s, LeafKind::ExactPredicate, r, c)?,
        })
    }
    fn write(&self, s: &Stamp, w: &mut Vec<u8>, c: &dyn NativeCodecA) -> Result<()> {
        check(self.count > 0, Error::Invalid)?;
        self.item.write(s, LeafKind::ItemHolder, w, c)?;
        put_vi(w, self.count);
        self.expected_components
            .write(s, LeafKind::ExactPredicate, w, c)
    }
}
body!(ItemCostWire, ItemCost);
/// createFromStream observed sequence. Names like out_of_stock/uses/
/// special_price_diff cannot be assigned from cut method/constructor tail.
/// Native verifies exact missing constructor/getters/writer + codec binding.
/// ItemStack.STREAM_CODEC is NOT optional or ItemStackTemplate.
#[derive(Clone, Debug, PartialEq)]
pub struct MerchantOfferWire {
    pub cost_a: ItemCostWire,
    pub result: LeafWire,
    pub cost_b_optional: LeafWire,
    pub flag_after_costs: bool,
    pub ints_before_float: [i32; 4],
    pub float_field: f32,
    pub int_after_float: i32,
}
impl Body for MerchantOfferWire {
    fn read(s: &Stamp, r: &mut Cursor<'_>, c: &dyn NativeCodecA) -> Result<Self> {
        let cost_a = ItemCostWire::read(s, r, c)?;
        let result = LeafWire::read(s, LeafKind::MerchantResultStream, r, c)?;
        let cost_b_optional = LeafWire::read(s, LeafKind::OptionalItemCost, r, c)?;
        Ok(Self {
            cost_a,
            result,
            cost_b_optional,
            flag_after_costs: r.boolean()?,
            ints_before_float: [r.i32()?, r.i32()?, r.i32()?, r.i32()?],
            float_field: r.f32()?,
            int_after_float: r.i32()?,
        })
    }
    fn write(&self, s: &Stamp, w: &mut Vec<u8>, c: &dyn NativeCodecA) -> Result<()> {
        self.cost_a.write(s, w, c)?;
        self.result.write(s, LeafKind::MerchantResultStream, w, c)?;
        self.cost_b_optional
            .write(s, LeafKind::OptionalItemCost, w, c)?;
        w.push(u8::from(self.flag_after_costs));
        for i in self.ints_before_float {
            put_i32(w, i);
        }
        put_f32(w, self.float_field)?;
        put_i32(w, self.int_after_float);
        Ok(())
    }
}
body!(MerchantOfferWire, MerchantOffer);
/// Composite: MapDecorationType, three BYTE fields, optional Component.
/// Getter bootstrap/constructor absent: retain bytes in proven codec order,
/// do not assume rotation normalization or numeric holder encoding.
#[derive(Clone, Debug, PartialEq)]
pub struct MapDecorationWire {
    pub decoration_type: LeafWire,
    pub ordered_bytes: [i8; 3],
    pub optional_name: LeafWire,
}
impl Body for MapDecorationWire {
    fn read(s: &Stamp, r: &mut Cursor<'_>, c: &dyn NativeCodecA) -> Result<Self> {
        Ok(Self {
            decoration_type: LeafWire::read(s, LeafKind::MapDecorationType, r, c)?,
            ordered_bytes: [r.byte()? as i8, r.byte()? as i8, r.byte()? as i8],
            optional_name: LeafWire::read(s, LeafKind::OptionalComponent, r, c)?,
        })
    }
    fn write(&self, s: &Stamp, w: &mut Vec<u8>, c: &dyn NativeCodecA) -> Result<()> {
        self.decoration_type
            .write(s, LeafKind::MapDecorationType, w, c)?;
        for n in self.ordered_bytes {
            w.push(n as u8);
        }
        self.optional_name
            .write(s, LeafKind::OptionalComponent, w, c)
    }
}
body!(MapDecorationWire, MapDecoration);
/// Difficulty's semantic IDs 0..3 and WRAP ByIdMap call visible. No stream
/// width or exact out-of-range stream behavior inferred from them.
#[derive(Clone, Debug, PartialEq)]
pub struct DifficultyWire {
    pub native_value: LeafWire,
}
impl Body for DifficultyWire {
    fn read(s: &Stamp, r: &mut Cursor<'_>, c: &dyn NativeCodecA) -> Result<Self> {
        Ok(Self {
            native_value: LeafWire::read(s, LeafKind::Difficulty, r, c)?,
        })
    }
    fn write(&self, s: &Stamp, w: &mut Vec<u8>, c: &dyn NativeCodecA) -> Result<()> {
        self.native_value.write(s, LeafKind::Difficulty, w, c)
    }
}
body!(DifficultyWire, Difficulty);
/// STATIC two Vec3.STREAM_CODEC then two FLOAT. Actual Vec3 wire not
/// attached; no f64 triples/LpVec3 guess. Getter targets not attached.
#[derive(Clone, Debug, PartialEq)]
pub struct PositionMoveRotationWire {
    pub vectors: [LeafWire; 2],
    pub ordered_floats: [f32; 2],
}
impl Body for PositionMoveRotationWire {
    fn read(s: &Stamp, r: &mut Cursor<'_>, c: &dyn NativeCodecA) -> Result<Self> {
        Ok(Self {
            vectors: [
                LeafWire::read(s, LeafKind::Vec3, r, c)?,
                LeafWire::read(s, LeafKind::Vec3, r, c)?,
            ],
            ordered_floats: [r.f32()?, r.f32()?],
        })
    }
    fn write(&self, s: &Stamp, w: &mut Vec<u8>, c: &dyn NativeCodecA) -> Result<()> {
        for v in &self.vectors {
            v.write(s, LeafKind::Vec3, w, c)?;
        }
        for a in self.ordered_floats {
            put_f32(w, a)?;
        }
        Ok(())
    }
}
body!(PositionMoveRotationWire, PositionMoveRotation);
/// STATIC trusted CONTEXT_FREE Component + BYTE_ARRAY.apply(operation).
/// Operation bootstrap absent: no claimed optional favicon/array prefix,
/// PNG validation or content fetching. Native codec supplies exact field.
#[derive(Clone, Debug, PartialEq)]
pub struct ServerDataWire {
    pub context_free_component: LeafWire,
    pub transformed_byte_array: LeafWire,
}
impl Body for ServerDataWire {
    fn read(s: &Stamp, r: &mut Cursor<'_>, c: &dyn NativeCodecA) -> Result<Self> {
        Ok(Self {
            context_free_component: LeafWire::read(s, LeafKind::ContextFreeTrustedComponent, r, c)?,
            transformed_byte_array: LeafWire::read(s, LeafKind::ServerDataArrayOperation, r, c)?,
        })
    }
    fn write(&self, s: &Stamp, w: &mut Vec<u8>, c: &dyn NativeCodecA) -> Result<()> {
        self.context_free_component
            .write(s, LeafKind::ContextFreeTrustedComponent, w, c)?;
        self.transformed_byte_array
            .write(s, LeafKind::ServerDataArrayOperation, w, c)
    }
}
body!(ServerDataWire, ServerData);

#[cfg(test)]
mod tests {
    use super::*;
    // Synthetic helper markers/lengths only! No cookie account data, URI
    // navigation, registry inference, real bytecode/packet capture or parity.
    struct Fixture {
        revision: u8,
    }
    fn f() -> Fixture {
        Fixture { revision: 1 }
    }
    fn ctx() -> Context {
        Context {
            protocol: 777,
            connection: 1,
            generation: 2,
            registry_identity: 3,
            registry_epoch: 4,
            registry_revision: 5,
            auth_epoch: 6,
        }
    }
    fn marker(r: &mut Cursor<'_>, n: u8) -> Result<()> {
        check(r.byte()? == n, Error::Invalid)
    }
    fn fixture_array(r: &mut Cursor<'_>) -> Result<Vec<u8>> {
        let b = r.take(2)?;
        let n = u16::from_be_bytes([b[0], b[1]]) as usize;
        max(n, MAX_COOKIE_BYTES)?;
        Ok(r.take(n)?.to_vec())
    }
    impl NativeCodecA for Fixture {
        fn bind(&self, schema: Schema, context: Context) -> Result<Stamp> {
            Ok(Stamp {
                schema,
                context,
                codec_revision: [self.revision; 32],
            })
        }
        fn decode_leaf(&self, _: &Stamp, k: LeafKind, r: &mut Cursor<'_>) -> Result<Meaning> {
            Ok(match k {
                LeafKind::Identifier => {
                    marker(r, 0xa1)?;
                    Meaning::Identifier("demo:key".into())
                }
                LeafKind::CookieArray5120 => Meaning::Bytes(fixture_array(r)?),
                LeafKind::NullableCookie5120 => Meaning::NullableBytes(if r.boolean()? {
                    Some(fixture_array(r)?)
                } else {
                    None
                }),
                LeafKind::LinkListCount => Meaning::Count(r.byte()? as usize),
                LeafKind::LinkEither => match r.byte()? {
                    0 => Meaning::KnownLink(5),
                    1 => Meaning::CustomLink,
                    _ => return Err(Error::Invalid),
                },
                LeafKind::LinkUtf8 => {
                    marker(r, 0xa2)?;
                    Meaning::LinkText("demo:untrusted".into())
                }
                LeafKind::ItemHolder => {
                    marker(r, 0xb1)?;
                    Meaning::RegistryIdentity("demo:item".into())
                }
                LeafKind::ExactPredicate => {
                    marker(r, 0xb2)?;
                    Meaning::ExactPredicate
                }
                LeafKind::MerchantResultStream => {
                    marker(r, 0xb3)?;
                    Meaning::NonEmptyStack
                }
                LeafKind::OptionalItemCost => {
                    marker(r, 0xb4)?;
                    Meaning::OptionalCost { present: true }
                }
                LeafKind::MapDecorationType => {
                    marker(r, 0xb5)?;
                    Meaning::RegistryIdentity("demo:icon".into())
                }
                LeafKind::OptionalComponent => Meaning::OptionalComponent {
                    present: r.boolean()?,
                },
                LeafKind::Difficulty => {
                    Meaning::Difficulty(Difficulty::from_constructor_id(i32::from(r.byte()?))?)
                }
                LeafKind::Vec3 => {
                    let n = r.byte()?;
                    check(n == 0xc1 || n == 0xc2, Error::Invalid)?;
                    Meaning::Vec3([f64::from(n), 2., 3.])
                }
                LeafKind::ContextFreeTrustedComponent => {
                    marker(r, 0xc3)?;
                    Meaning::TrustedComponent
                }
                LeafKind::ServerDataArrayOperation => {
                    marker(r, 0xc4)?;
                    Meaning::TransformedArray
                }
            })
        }
        fn validate_leaf(&self, _: &Stamp, _: LeafKind, _: &Meaning) -> Result<()> {
            Ok(())
        }
    }
    macro_rules! rt {
        ($t:ty,$raw:expr) => {
            let raw: &[u8] = $raw;
            let c = ctx();
            let f = f();
            let p = <$t>::decode_exact(raw, c, &f).unwrap();
            let mut out = Vec::new();
            p.encode(&mut out, c, &f).unwrap();
            assert_eq!(&out[..], raw);
            assert_eq!(<$t>::decode_exact(&out, c, &f).unwrap(), p);
        };
    }
    #[test]
    fn store_cookie() {
        rt!(StoreCookiePayload, &[0xa1, 0, 2, 1, 2]);
    }
    #[test]
    fn store_empty_cookie() {
        rt!(StoreCookiePayload, &[0xa1, 0, 0]);
    }
    #[test]
    fn cookie_exact_cap() {
        let mut b = vec![0xa1, 0x14, 0];
        b.extend(vec![0; 5120]);
        rt!(StoreCookiePayload, &b);
    }
    #[test]
    fn response_absent() {
        rt!(CookieResponsePayload, &[0xa1, 0]);
    }
    #[test]
    fn response_present_empty() {
        rt!(CookieResponsePayload, &[0xa1, 1, 0, 0]);
    }
    #[test]
    fn response_present() {
        rt!(CookieResponsePayload, &[0xa1, 1, 0, 1, 7]);
    }
    #[test]
    fn links_empty() {
        rt!(ServerLinksUntrusted, &[0]);
    }
    #[test]
    fn links_two_forms() {
        rt!(ServerLinksUntrusted, &[2, 0, 0xa2, 1, 0xa2]);
    }
    #[test]
    fn cost() {
        rt!(ItemCostWire, &[0xb1, 0xac, 2, 0xb2]);
    }
    #[test]
    fn offer() {
        let mut b = vec![0xb1, 1, 0xb2, 0xb3, 0xb4, 1];
        for n in [1i32, 2, 3, -4] {
            b.extend(n.to_be_bytes());
        }
        b.extend(0.5f32.to_bits().to_be_bytes());
        b.extend(5i32.to_be_bytes());
        rt!(MerchantOfferWire, &b);
    }
    #[test]
    fn map_decoration() {
        rt!(MapDecorationWire, &[0xb5, 0xff, 0, 7, 0]);
    }
    #[test]
    fn map_decoration_named() {
        rt!(MapDecorationWire, &[0xb5, 1, 2, 3, 1]);
    }
    #[test]
    fn difficulty_values() {
        for i in 0..=3 {
            rt!(DifficultyWire, &[i]);
        }
    }
    #[test]
    fn position_move_rotation() {
        let mut b = vec![0xc1, 0xc2];
        b.extend(10.0f32.to_bits().to_be_bytes());
        b.extend((-5.0f32).to_bits().to_be_bytes());
        rt!(PositionMoveRotationWire, &b);
    }
    #[test]
    fn server_data() {
        rt!(ServerDataWire, &[0xc3, 0xc4]);
    }
    #[test]
    fn cookie_oversize() {
        assert_eq!(
            StoreCookiePayload::decode_exact(&[0xa1, 0x14, 1], ctx(), &f()),
            Err(Error::Limit)
        );
    }
    #[test]
    fn no_verified_codec() {
        let mut b = &[0xa1, 0, 0][..];
        assert!(StoreCookiePayload::decode(&mut b).is_err());
        assert_eq!(b, &[0xa1, 0, 0]);
        assert!(StoreCookiePayload::decode_with(&mut b, ctx(), &MissingCodec).is_err());
    }
    #[test]
    fn stale_and_atomic_out() {
        let p = StoreCookiePayload::decode_exact(&[0xa1, 0, 0], ctx(), &f()).unwrap();
        let mut o = vec![1];
        let mut stale = ctx();
        stale.generation += 1;
        assert!(p.encode(&mut o, stale, &f()).is_err());
        assert!(p.encode(&mut o, ctx(), &Fixture { revision: 2 }).is_err());
        assert_eq!(o, vec![1]);
    }
    #[test]
    fn unknown_leaf_no_advance() {
        let mut b = &[0xb1, 1, 0x99][..];
        assert!(ItemCostWire::decode_with(&mut b, ctx(), &f()).is_err());
        assert_eq!(b, &[0xb1, 1, 0x99]);
    }
    #[test]
    fn no_assumed_semantic_wire_ids() {
        assert_eq!(Difficulty::Hard.constructor_id(), 3);
        assert_eq!(known_link_shown_name(5), Some("community"));
        assert_eq!(known_link_shown_name(6), None);
    }
    #[test]
    fn reject_nonfinite_offer_and_motion() {
        let mut b = vec![0xb1, 1, 0xb2, 0xb3, 0xb4, 0];
        b.extend([0; 16]);
        b.extend(f32::NAN.to_bits().to_be_bytes());
        b.extend([0; 4]);
        assert_eq!(
            MerchantOfferWire::decode_exact(&b, ctx(), &f()),
            Err(Error::Invalid)
        );
        let mut b = vec![0xc1, 0xc2];
        b.extend(f32::INFINITY.to_bits().to_be_bytes());
        b.extend([0; 4]);
        assert_eq!(
            PositionMoveRotationWire::decode_exact(&b, ctx(), &f()),
            Err(Error::Invalid)
        );
    }
    #[test]
    fn trailing() {
        assert_eq!(
            ServerDataWire::decode_exact(&[0xc3, 0xc4, 0], ctx(), &f()),
            Err(Error::Trailing)
        );
    }
}
