use super::*;
use crate::types::{
    DEFAULT_MAX_STRING_CHARS, Identifier, PacketReader, ProtocolResult, write_varint,
};
use bytes::{BufMut, BytesMut};
use std::collections::{BTreeMap, BTreeSet};

/// Actual MinMaxBounds.Ints persistent form: exact number or optional
/// min/max map; swapped bounds rejected. Absence of both means ANY.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IntBounds {
    pub min: Option<i32>,
    pub max: Option<i32>,
}
impl IntBounds {
    fn validate(&self) -> ProtocolResult<()> {
        if matches!((self.min,self.max),(Some(a),Some(b)) if a>b) {
            Err(rich_err("swapped integer bounds"))
        } else {
            Ok(())
        }
    }
    pub(super) fn to_dfu(self) -> ProtocolResult<DfuNbt> {
        self.validate()?;
        if let Some(a) = self.min.filter(|a| self.max == Some(*a)) {
            return Ok(DfuNbt::Int(a));
        }
        let mut m = BTreeMap::new();
        if let Some(v) = self.min {
            put_field(&mut m, "min", DfuNbt::Int(v));
        }
        if let Some(v) = self.max {
            put_field(&mut m, "max", DfuNbt::Int(v));
        }
        Ok(DfuNbt::Compound(m))
    }
    pub(super) fn from_dfu(v: DfuNbt) -> ProtocolResult<Self> {
        let result = if let DfuNbt::Compound(mut m) = v {
            let min = take_field(&mut m, "min")
                .map(DfuNbt::into_int)
                .transpose()?;
            let max = take_field(&mut m, "max")
                .map(DfuNbt::into_int)
                .transpose()?;
            strict_fields(&m)?;
            Self { min, max }
        } else {
            let v = v.into_int()?;
            Self {
                min: Some(v),
                max: Some(v),
            }
        };
        result.validate()?;
        Ok(result)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DoubleBounds {
    pub min: Option<f64>,
    pub max: Option<f64>,
}
pub(super) fn dfu_double(v: DfuNbt) -> ProtocolResult<f64> {
    let v = if let DfuNbt::Byte(n) = v {
        f64::from(n)
    } else if let DfuNbt::Short(n) = v {
        f64::from(n)
    } else if let DfuNbt::Int(n) = v {
        f64::from(n)
    } else if let DfuNbt::Long(n) = v {
        n as f64
    } else if let DfuNbt::Float(n) = v {
        f64::from(n)
    } else if let DfuNbt::Double(n) = v {
        n
    } else {
        return Err(rich_err("expected DFU double"));
    };
    if v.is_finite() {
        Ok(v)
    } else {
        Err(rich_err("nonfinite DFU double"))
    }
}
impl DoubleBounds {
    fn validate(&self) -> ProtocolResult<()> {
        if self.min.is_some_and(|v| !v.is_finite())
            || self.max.is_some_and(|v| !v.is_finite())
            || matches!((self.min,self.max),(Some(a),Some(b)) if a>b)
        {
            Err(rich_err("invalid double bounds"))
        } else {
            Ok(())
        }
    }
    pub(super) fn to_dfu(self) -> ProtocolResult<DfuNbt> {
        self.validate()?;
        if let Some(a) = self.min.filter(|a| self.max == Some(*a)) {
            return Ok(DfuNbt::Double(a));
        }
        let mut m = BTreeMap::new();
        if let Some(v) = self.min {
            put_field(&mut m, "min", DfuNbt::Double(v));
        }
        if let Some(v) = self.max {
            put_field(&mut m, "max", DfuNbt::Double(v));
        }
        Ok(DfuNbt::Compound(m))
    }
    pub(super) fn from_dfu(v: DfuNbt) -> ProtocolResult<Self> {
        let result = if let DfuNbt::Compound(mut m) = v {
            let min = take_field(&mut m, "min").map(dfu_double).transpose()?;
            let max = take_field(&mut m, "max").map(dfu_double).transpose()?;
            strict_fields(&m)?;
            Self { min, max }
        } else {
            let v = dfu_double(v)?;
            Self {
                min: Some(v),
                max: Some(v),
            }
        };
        result.validate()?;
        Ok(result)
    }
}
pub(super) fn take_bounds(m: &mut DfuFields, key: &str) -> ProtocolResult<IntBounds> {
    Ok(take_field(m, key)
        .map(IntBounds::from_dfu)
        .transpose()?
        .unwrap_or_default())
}
pub(super) fn put_bounds(m: &mut DfuFields, key: &str, v: &IntBounds) -> ProtocolResult<()> {
    if *v != IntBounds::default() {
        put_field(m, key, v.to_dfu()?);
    }
    Ok(())
}
/// Persistent registry HolderSet by resource name or tag. Direct inline
/// registry definitions intentionally fail closed: without registry context
/// they cannot be resolved/validated. Never invent numeric IDs from names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NamedHolderSet {
    Tag(Identifier),
    Direct(Vec<Identifier>),
}
impl NamedHolderSet {
    pub(super) fn to_dfu(&self) -> ProtocolResult<DfuNbt> {
        match self {
            Self::Tag(id) => Ok(DfuNbt::string(&format!("#{}", id.as_str()))),
            Self::Direct(ids) => {
                if ids.len() > MAX_LIST {
                    return Err(rich_err("holder set limit"));
                }
                let mut seen = BTreeSet::new();
                for id in ids {
                    if !seen.insert(id) {
                        return Err(rich_err("duplicate holder"));
                    }
                }
                if let [id] = ids.as_slice() {
                    Ok(DfuNbt::string(id.as_str()))
                } else {
                    Ok(DfuNbt::List(
                        ids.iter().map(|id| DfuNbt::string(id.as_str())).collect(),
                    ))
                }
            }
        }
    }
    pub(super) fn from_dfu(v: DfuNbt) -> ProtocolResult<Self> {
        if let DfuNbt::String(v) = v {
            let s = v.to_scalar_string()?;
            if let Some(tag) = s.strip_prefix('#') {
                Ok(Self::Tag(Identifier::parse(tag)?))
            } else {
                Ok(Self::Direct(vec![Identifier::parse(&s)?]))
            }
        } else {
            let values = v.into_list()?;
            if values.len() > MAX_LIST {
                return Err(rich_err("holder set limit"));
            }
            let mut seen = BTreeSet::new();
            let mut ids = Vec::with_capacity(values.len());
            for v in values {
                let id = v.into_id()?;
                if !seen.insert(id.clone()) {
                    return Err(rich_err("duplicate holder"));
                }
                ids.push(id);
            }
            Ok(Self::Direct(ids))
        }
    }
}
pub(super) fn take_named(m: &mut DfuFields, k: &str) -> ProtocolResult<Option<NamedHolderSet>> {
    take_field(m, k).map(NamedHolderSet::from_dfu).transpose()
}
pub(super) fn put_named(
    m: &mut DfuFields,
    k: &str,
    v: Option<&NamedHolderSet>,
) -> ProtocolResult<()> {
    if let Some(v) = v {
        put_field(m, k, v.to_dfu()?);
    }
    Ok(())
}

pub(super) fn snbt_quote(s: &JavaString, out: &mut String) -> ProtocolResult<()> {
    let s = s.to_scalar_string()?;
    out.push('"');
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => return Err(rich_err("unsupported SNBT control string")),
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(())
}
pub(super) fn snbt_encode(
    v: &DfuNbt,
    out: &mut String,
    d: usize,
    budget: &mut usize,
) -> ProtocolResult<()> {
    rich_depth(d)?;
    *budget = budget
        .checked_sub(1)
        .ok_or_else(|| rich_err("SNBT node limit"))?;
    match v {
        DfuNbt::Byte(n) => out.push_str(&format!("{n}b")),
        DfuNbt::Short(n) => out.push_str(&format!("{n}s")),
        DfuNbt::Int(n) => out.push_str(&n.to_string()),
        DfuNbt::Long(n) => out.push_str(&format!("{n}L")),
        DfuNbt::Float(n) => {
            if !n.is_finite() {
                return Err(rich_err("nonfinite SNBT float"));
            }
            out.push_str(&format!("{n}f"));
        }
        DfuNbt::Double(n) => {
            if !n.is_finite() {
                return Err(rich_err("nonfinite SNBT double"));
            }
            out.push_str(&format!("{n}d"));
        }
        DfuNbt::String(v) => snbt_quote(v, out)?,
        DfuNbt::List(values) => {
            if values.len() > MAX_LIST {
                return Err(rich_err("SNBT list limit"));
            }
            out.push('[');
            for (i, v) in values.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                snbt_encode(v, out, d + 1, budget)?;
            }
            out.push(']');
        }
        DfuNbt::Compound(m) => {
            if m.len() > MAX_LIST {
                return Err(rich_err("SNBT compound limit"));
            }
            out.push('{');
            for (i, (k, v)) in m.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                snbt_quote(k, out)?;
                out.push(':');
                snbt_encode(v, out, d + 1, budget)?;
            }
            out.push('}');
        }
        DfuNbt::ByteArray(v) => {
            if v.len() > MAX_LIST {
                return Err(rich_err("SNBT byte array limit"));
            }
            out.push_str("[B;");
            for (i, n) in v.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                out.push_str(&format!("{n}b"));
            }
            out.push(']');
        }
        DfuNbt::IntArray(v) => {
            if v.len() > MAX_LIST {
                return Err(rich_err("SNBT int array limit"));
            }
            out.push_str("[I;");
            for (i, n) in v.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                out.push_str(&n.to_string());
            }
            out.push(']');
        }
        DfuNbt::LongArray(v) => {
            if v.len() > MAX_LIST {
                return Err(rich_err("SNBT long array limit"));
            }
            out.push_str("[L;");
            for (i, n) in v.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                out.push_str(&format!("{n}L"));
            }
            out.push(']');
        }
    }
    if out.len() > MAX_NBT_BYTES {
        return Err(rich_err("SNBT byte limit"));
    }
    Ok(())
}
pub(super) struct SnbtParser<'a> {
    s: &'a str,
    at: usize,
    budget: usize,
}
impl<'a> SnbtParser<'a> {
    fn rest(&self) -> &'a str {
        &self.s[self.at..]
    }
    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }
    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += c.len_utf8();
        Some(c)
    }
    fn space(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.bump();
        }
    }
    fn eat(&mut self, c: char) -> bool {
        self.space();
        if self.peek() == Some(c) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn require(&mut self, c: char) -> ProtocolResult<()> {
        if self.eat(c) {
            Ok(())
        } else {
            Err(rich_err(format!("expected SNBT {c}")))
        }
    }
    fn quoted(&mut self) -> ProtocolResult<String> {
        let quote = self.bump().ok_or_else(|| rich_err("missing SNBT quote"))?;
        let mut s = String::new();
        loop {
            let c = self
                .bump()
                .ok_or_else(|| rich_err("unterminated SNBT string"))?;
            if c == quote {
                return Ok(s);
            }
            if c == '\\' {
                let e = self
                    .bump()
                    .ok_or_else(|| rich_err("SNBT escape truncated"))?;
                if e != quote && e != '\\' {
                    return Err(rich_err("unsupported SNBT escape"));
                }
                s.push(e);
            } else {
                if c.is_control() {
                    return Err(rich_err("unsupported SNBT control character"));
                }
                s.push(c);
            }
        }
    }
    fn bare(&mut self) -> ProtocolResult<String> {
        self.space();
        let start = self.at;
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '.'))
        {
            self.bump();
        }
        if start == self.at {
            return Err(rich_err("unsupported SNBT token"));
        }
        Ok(self.s[start..self.at].to_owned())
    }
    pub(super) fn string(&mut self) -> ProtocolResult<String> {
        self.space();
        if matches!(self.peek(), Some('"' | '\'')) {
            self.quoted()
        } else {
            self.bare()
        }
    }
    fn value(&mut self, d: usize) -> ProtocolResult<DfuNbt> {
        rich_depth(d)?;
        self.budget = self
            .budget
            .checked_sub(1)
            .ok_or_else(|| rich_err("SNBT node limit"))?;
        self.space();
        match self.peek() {
            Some('{') => {
                self.bump();
                let mut m = BTreeMap::new();
                if !self.eat('}') {
                    loop {
                        if m.len() >= MAX_LIST {
                            return Err(rich_err("SNBT compound limit"));
                        }
                        let key = JavaString::from_text(&self.string()?);
                        self.require(':')?;
                        let v = self.value(d + 1)?;
                        if m.insert(key, v).is_some() {
                            return Err(rich_err("duplicate SNBT key"));
                        }
                        if self.eat('}') {
                            break;
                        }
                        self.require(',')?;
                    }
                }
                Ok(DfuNbt::Compound(m))
            }
            Some('[') => {
                self.bump();
                self.space();
                let saved = self.at;
                let array = match self.peek() {
                    Some('B' | 'b' | 'I' | 'i' | 'L' | 'l') => {
                        let k = self.bump().unwrap_or(' ');
                        if self.eat(';') {
                            Some(k.to_ascii_uppercase())
                        } else {
                            self.at = saved;
                            None
                        }
                    }
                    _ => None,
                };
                let mut v = Vec::new();
                if !self.eat(']') {
                    loop {
                        if v.len() >= MAX_LIST {
                            return Err(rich_err("SNBT list limit"));
                        }
                        v.push(self.value(d + 1)?);
                        if self.eat(']') {
                            break;
                        }
                        self.require(',')?;
                    }
                }
                if let Some(kind) = array {
                    match kind {
                        'B' => Ok(DfuNbt::ByteArray(
                            v.into_iter()
                                .map(|v| {
                                    if let DfuNbt::Byte(n) = v {
                                        Ok(n)
                                    } else {
                                        Err(rich_err("expected SNBT byte array value"))
                                    }
                                })
                                .collect::<ProtocolResult<Vec<_>>>()?,
                        )),
                        'I' => Ok(DfuNbt::IntArray(
                            v.into_iter()
                                .map(|v| {
                                    if let DfuNbt::Int(n) = v {
                                        Ok(n)
                                    } else {
                                        Err(rich_err("expected SNBT int array value"))
                                    }
                                })
                                .collect::<ProtocolResult<Vec<_>>>()?,
                        )),
                        'L' => Ok(DfuNbt::LongArray(
                            v.into_iter()
                                .map(|v| {
                                    if let DfuNbt::Long(n) = v {
                                        Ok(n)
                                    } else {
                                        Err(rich_err("expected SNBT long array value"))
                                    }
                                })
                                .collect::<ProtocolResult<Vec<_>>>()?,
                        )),
                        _ => Err(rich_err("unknown SNBT array type")),
                    }
                } else {
                    Ok(DfuNbt::List(v))
                }
            }
            Some('"' | '\'') => Ok(DfuNbt::String(JavaString::from_text(&self.quoted()?))),
            Some(_) => {
                let token = self.bare()?;
                parse_snbt_atom(&token)
            }
            None => Err(rich_err("truncated SNBT")),
        }
    }
}
pub(super) fn parse_snbt_atom(s: &str) -> ProtocolResult<DfuNbt> {
    if s == "true" {
        return Ok(DfuNbt::Byte(1));
    }
    if s == "false" {
        return Ok(DfuNbt::Byte(0));
    }
    if let Ok(v) = s.parse::<i32>() {
        return Ok(DfuNbt::Int(v));
    }
    if let Some(last) = s.chars().last() {
        let base = &s[..s.len() - last.len_utf8()];
        match last.to_ascii_lowercase() {
            'b' => {
                if let Ok(v) = base.parse::<i8>() {
                    return Ok(DfuNbt::Byte(v));
                }
            }
            's' => {
                if let Ok(v) = base.parse::<i16>() {
                    return Ok(DfuNbt::Short(v));
                }
            }
            'l' => {
                if let Ok(v) = base.parse::<i64>() {
                    return Ok(DfuNbt::Long(v));
                }
            }
            'f' => {
                if let Ok(v) = base.parse::<f32>() {
                    return Ok(DfuNbt::Float(finite(v, "SNBT float")?));
                }
            }
            'd' => {
                if let Ok(v) = base.parse::<f64>() {
                    if !v.is_finite() {
                        return Err(rich_err("nonfinite SNBT double"));
                    }
                    return Ok(DfuNbt::Double(v));
                }
            }
            _ => {}
        }
    }
    let double = if s.contains('.') || s.contains('e') || s.contains('E') {
        s.parse::<f64>().ok()
    } else {
        None
    };
    if let Some(v) = double {
        if !v.is_finite() {
            return Err(rich_err("nonfinite SNBT double"));
        }
        return Ok(DfuNbt::Double(v));
    }
    // Ordinary unquoted strings are an actual SNBT form. Reject tokens
    // beginning with number/special sign when numeric conversion failed,
    // instead of silently converting an unsupported numeric suffix to text.
    if s.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '+' | '-' | '.')) {
        return Err(rich_err("unsupported SNBT numeric syntax"));
    }
    Ok(DfuNbt::String(JavaString::from_text(s)))
}
pub(super) fn snbt_to_dfu(s: &JavaString) -> ProtocolResult<DfuNbt> {
    let s = s.to_scalar_string()?;
    if s.len() > MAX_NBT_BYTES {
        return Err(rich_err("SNBT input limit"));
    }
    let mut p = SnbtParser {
        s: &s,
        at: 0,
        budget: MAX_RICH_NODES,
    };
    let v = p.value(0)?;
    p.space();
    if p.at != s.len() {
        return Err(rich_err("trailing SNBT input"));
    }
    Ok(v)
}
/// NbtPredicate genuinely contains a compound tag. Retains a typed tree, not
/// raw encoded bytes. Persistent flattened SNBT supports bounded canonical
/// scalar/array/list/compound forms; unsupported grammar fails closed.
#[derive(Debug, Clone, PartialEq)]
pub struct ComponentNbtPredicate {
    pub tag: BTreeMap<JavaString, DfuNbt>,
}
impl ComponentNbtPredicate {
    pub(super) fn to_dfu(&self) -> ProtocolResult<DfuNbt> {
        if self.tag.len() > MAX_LIST {
            return Err(rich_err("NBT predicate field limit"));
        }
        let mut budget = MAX_RICH_NODES;
        Ok(DfuNbt::Compound(
            self.tag
                .iter()
                .map(|(k, v)| Ok((k.clone(), v.clone_at(1, &mut budget)?)))
                .collect::<ProtocolResult<DfuFields>>()?,
        ))
    }
    pub(super) fn from_dfu(v: DfuNbt) -> ProtocolResult<Self> {
        Ok(Self { tag: v.into_map()? })
    }
    fn to_persistent(&self) -> ProtocolResult<DfuNbt> {
        let mut out = String::new();
        let mut budget = MAX_RICH_NODES;
        snbt_encode(&self.to_dfu()?, &mut out, 0, &mut budget)?;
        Ok(DfuNbt::string(&out))
    }
    fn from_persistent(v: DfuNbt) -> ProtocolResult<Self> {
        if let DfuNbt::String(s) = v {
            Self::from_dfu(snbt_to_dfu(&s)?)
        } else {
            Self::from_dfu(v)
        }
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.to_dfu()?.write_network(out)
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::from_dfu(DfuNbt::read_network(r)?)
    }
}
/// Concrete DFU codecs for collection predicate parameters. This trait is
/// implemented by actual structured predicate types; it does not defer
/// missing node semantics to a caller-supplied decoder.
pub(super) trait PredicateDfu: Sized {
    fn to_predicate(&self, depth: usize) -> ProtocolResult<DfuNbt>;
    fn from_predicate(v: DfuNbt, depth: usize) -> ProtocolResult<Self>;
}
#[derive(Debug, Clone, PartialEq)]
pub struct CountEntry<P> {
    pub test: P,
    pub count: IntBounds,
}
#[derive(Debug, Clone, PartialEq)]
pub struct CollectionPredicate<P> {
    pub contains: Option<Vec<P>>,
    pub counts: Option<Vec<CountEntry<P>>>,
    pub size: Option<IntBounds>,
}
impl<P> CollectionPredicate<P> {
    pub(super) fn to_dfu(&self, depth: usize) -> ProtocolResult<DfuNbt>
    where
        P: PredicateDfu,
    {
        rich_depth(depth)?;
        let mut m = BTreeMap::new();
        if let Some(values) = &self.contains {
            if values.len() > MAX_LIST {
                return Err(rich_err("predicate collection contains limit"));
            }
            put_field(
                &mut m,
                "contains",
                DfuNbt::List(
                    values
                        .iter()
                        .map(|v| v.to_predicate(depth + 1))
                        .collect::<ProtocolResult<Vec<_>>>()?,
                ),
            );
        }
        if let Some(values) = &self.counts {
            if values.len() > MAX_LIST {
                return Err(rich_err("predicate counts limit"));
            }
            let mut entries = Vec::with_capacity(values.len());
            for v in values {
                let mut e = BTreeMap::new();
                put_field(&mut e, "test", v.test.to_predicate(depth + 1)?);
                put_field(&mut e, "count", v.count.to_dfu()?);
                entries.push(DfuNbt::Compound(e));
            }
            put_field(&mut m, "count", DfuNbt::List(entries));
        }
        if let Some(v) = self.size {
            put_field(&mut m, "size", v.to_dfu()?);
        }
        Ok(DfuNbt::Compound(m))
    }
    pub(super) fn from_dfu(v: DfuNbt, depth: usize) -> ProtocolResult<Self>
    where
        P: PredicateDfu,
    {
        rich_depth(depth)?;
        let mut m = v.into_map()?;
        let contains = take_field(&mut m, "contains")
            .map(|v| {
                let values = v.into_list()?;
                if values.len() > MAX_LIST {
                    return Err(rich_err("predicate contains limit"));
                }
                values
                    .into_iter()
                    .map(|v| P::from_predicate(v, depth + 1))
                    .collect::<ProtocolResult<Vec<_>>>()
            })
            .transpose()?;
        let counts = take_field(&mut m, "count")
            .map(|v| {
                let values = v.into_list()?;
                if values.len() > MAX_LIST {
                    return Err(rich_err("predicate counts limit"));
                }
                values
                    .into_iter()
                    .map(|v| {
                        let mut e = v.into_map()?;
                        let test = P::from_predicate(required_field(&mut e, "test")?, depth + 1)?;
                        let count = IntBounds::from_dfu(required_field(&mut e, "count")?)?;
                        strict_fields(&e)?;
                        Ok(CountEntry { test, count })
                    })
                    .collect::<ProtocolResult<Vec<_>>>()
            })
            .transpose()?;
        let size = take_field(&mut m, "size")
            .map(IntBounds::from_dfu)
            .transpose()?;
        strict_fields(&m)?;
        Ok(Self {
            contains,
            counts,
            size,
        })
    }
}
pub(super) fn put_collection<P: PredicateDfu>(
    m: &mut DfuFields,
    k: &str,
    v: Option<&CollectionPredicate<P>>,
    d: usize,
) -> ProtocolResult<()> {
    if let Some(v) = v {
        put_field(m, k, v.to_dfu(d + 1)?);
    }
    Ok(())
}
pub(super) fn take_collection<P: PredicateDfu>(
    m: &mut DfuFields,
    k: &str,
    d: usize,
) -> ProtocolResult<Option<CollectionPredicate<P>>> {
    take_field(m, k)
        .map(|v| CollectionPredicate::from_dfu(v, d + 1))
        .transpose()
}
#[derive(Debug, Clone, PartialEq)]
pub struct EnchantmentPredicate {
    pub enchantments: Option<NamedHolderSet>,
    pub levels: IntBounds,
}
impl PredicateDfu for EnchantmentPredicate {
    fn to_predicate(&self, _d: usize) -> ProtocolResult<DfuNbt> {
        let mut m = BTreeMap::new();
        put_named(&mut m, "enchantments", self.enchantments.as_ref())?;
        put_bounds(&mut m, "levels", &self.levels)?;
        Ok(DfuNbt::Compound(m))
    }
    fn from_predicate(v: DfuNbt, _d: usize) -> ProtocolResult<Self> {
        let mut m = v.into_map()?;
        let enchantments = take_named(&mut m, "enchantments")?;
        let levels = take_bounds(&mut m, "levels")?;
        strict_fields(&m)?;
        Ok(Self {
            enchantments,
            levels,
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct MobEffectPredicateEntry {
    pub amplifier: IntBounds,
    pub duration: IntBounds,
    pub ambient: Option<bool>,
    pub visible: Option<bool>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct MobEffectsPredicate {
    pub effects: BTreeMap<Identifier, MobEffectPredicateEntry>,
}
impl PredicateDfu for MobEffectsPredicate {
    fn to_predicate(&self, _d: usize) -> ProtocolResult<DfuNbt> {
        let mut m = BTreeMap::new();
        for (id, v) in &self.effects {
            let mut e = BTreeMap::new();
            put_bounds(&mut e, "amplifier", &v.amplifier)?;
            put_bounds(&mut e, "duration", &v.duration)?;
            if let Some(n) = v.ambient {
                put_field(&mut e, "ambient", DfuNbt::Byte(i8::from(n)));
            }
            if let Some(n) = v.visible {
                put_field(&mut e, "visible", DfuNbt::Byte(i8::from(n)));
            }
            put_field(&mut m, id.as_str(), DfuNbt::Compound(e));
        }
        Ok(DfuNbt::Compound(m))
    }
    fn from_predicate(v: DfuNbt, _d: usize) -> ProtocolResult<Self> {
        let mut effects = BTreeMap::new();
        for (id, v) in v.into_map()? {
            let id = Identifier::parse(&id.to_scalar_string()?)?;
            let mut m = v.into_map()?;
            let value = MobEffectPredicateEntry {
                amplifier: take_bounds(&mut m, "amplifier")?,
                duration: take_bounds(&mut m, "duration")?,
                ambient: dbool(&mut m, "ambient")?,
                visible: dbool(&mut m, "visible")?,
            };
            strict_fields(&m)?;
            if effects.insert(id, value).is_some() {
                return Err(rich_err("duplicate mob effect predicate"));
            }
        }
        Ok(Self { effects })
    }
}
pub(super) fn firework_shape_name(v: FireworkShape) -> &'static str {
    match v {
        FireworkShape::SmallBall => "small_ball",
        FireworkShape::LargeBall => "large_ball",
        FireworkShape::Star => "star",
        FireworkShape::Creeper => "creeper",
        FireworkShape::Burst => "burst",
    }
}
pub(super) fn parse_firework_shape(s: &str) -> ProtocolResult<FireworkShape> {
    match s {
        "small_ball" => Ok(FireworkShape::SmallBall),
        "large_ball" => Ok(FireworkShape::LargeBall),
        "star" => Ok(FireworkShape::Star),
        "creeper" => Ok(FireworkShape::Creeper),
        "burst" => Ok(FireworkShape::Burst),
        _ => Err(rich_err("unknown firework shape")),
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct FireworkPredicate {
    pub shape: Option<FireworkShape>,
    pub twinkle: Option<bool>,
    pub trail: Option<bool>,
}
impl PredicateDfu for FireworkPredicate {
    fn to_predicate(&self, _d: usize) -> ProtocolResult<DfuNbt> {
        let mut m = BTreeMap::new();
        if let Some(v) = self.shape {
            put_field(&mut m, "shape", DfuNbt::string(firework_shape_name(v)));
        }
        if let Some(v) = self.twinkle {
            put_field(&mut m, "has_twinkle", DfuNbt::Byte(i8::from(v)));
        }
        if let Some(v) = self.trail {
            put_field(&mut m, "has_trail", DfuNbt::Byte(i8::from(v)));
        }
        Ok(DfuNbt::Compound(m))
    }
    fn from_predicate(v: DfuNbt, _d: usize) -> ProtocolResult<Self> {
        let mut m = v.into_map()?;
        let shape = take_field(&mut m, "shape")
            .map(|v| parse_firework_shape(&v.into_scalar()?))
            .transpose()?;
        let twinkle = dbool(&mut m, "has_twinkle")?;
        let trail = dbool(&mut m, "has_trail")?;
        strict_fields(&m)?;
        Ok(Self {
            shape,
            twinkle,
            trail,
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct WritablePagePredicate(pub JavaString);
impl PredicateDfu for WritablePagePredicate {
    fn to_predicate(&self, _d: usize) -> ProtocolResult<DfuNbt> {
        Ok(DfuNbt::String(self.0.clone()))
    }
    fn from_predicate(v: DfuNbt, _d: usize) -> ProtocolResult<Self> {
        Ok(Self(v.into_string()?))
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct WrittenPagePredicate(pub TextComponent);
impl PredicateDfu for WrittenPagePredicate {
    fn to_predicate(&self, d: usize) -> ProtocolResult<DfuNbt> {
        self.0.to_dfu(d + 1)
    }
    fn from_predicate(v: DfuNbt, d: usize) -> ProtocolResult<Self> {
        Ok(Self(TextComponent::from_dfu(v, d + 1)?))
    }
}
pub(super) fn attr_op_name(v: AttributeOperation) -> &'static str {
    match v {
        AttributeOperation::AddValue => "add_value",
        AttributeOperation::AddMultipliedBase => "add_multiplied_base",
        AttributeOperation::AddMultipliedTotal => "add_multiplied_total",
    }
}
pub(super) fn attr_op_parse(s: &str) -> ProtocolResult<AttributeOperation> {
    match s {
        "add_value" => Ok(AttributeOperation::AddValue),
        "add_multiplied_base" => Ok(AttributeOperation::AddMultipliedBase),
        "add_multiplied_total" => Ok(AttributeOperation::AddMultipliedTotal),
        _ => Err(rich_err("unknown attribute operation")),
    }
}
pub(super) fn slot_group_name(v: EquipmentSlotGroup) -> &'static str {
    match v {
        EquipmentSlotGroup::Any => "any",
        EquipmentSlotGroup::MainHand => "mainhand",
        EquipmentSlotGroup::OffHand => "offhand",
        EquipmentSlotGroup::Hand => "hand",
        EquipmentSlotGroup::Feet => "feet",
        EquipmentSlotGroup::Legs => "legs",
        EquipmentSlotGroup::Chest => "chest",
        EquipmentSlotGroup::Head => "head",
        EquipmentSlotGroup::Armor => "armor",
        EquipmentSlotGroup::Body => "body",
        EquipmentSlotGroup::Saddle => "saddle",
    }
}
pub(super) fn slot_group_parse(s: &str) -> ProtocolResult<EquipmentSlotGroup> {
    match s {
        "any" => Ok(EquipmentSlotGroup::Any),
        "mainhand" => Ok(EquipmentSlotGroup::MainHand),
        "offhand" => Ok(EquipmentSlotGroup::OffHand),
        "hand" => Ok(EquipmentSlotGroup::Hand),
        "feet" => Ok(EquipmentSlotGroup::Feet),
        "legs" => Ok(EquipmentSlotGroup::Legs),
        "chest" => Ok(EquipmentSlotGroup::Chest),
        "head" => Ok(EquipmentSlotGroup::Head),
        "armor" => Ok(EquipmentSlotGroup::Armor),
        "body" => Ok(EquipmentSlotGroup::Body),
        "saddle" => Ok(EquipmentSlotGroup::Saddle),
        _ => Err(rich_err("unknown slot group")),
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct AttributeEntryPredicate {
    pub attribute: Option<NamedHolderSet>,
    pub id: Option<Identifier>,
    pub amount: DoubleBounds,
    pub operation: Option<AttributeOperation>,
    pub slot: Option<EquipmentSlotGroup>,
}
impl PredicateDfu for AttributeEntryPredicate {
    fn to_predicate(&self, _d: usize) -> ProtocolResult<DfuNbt> {
        let mut m = BTreeMap::new();
        put_named(&mut m, "attribute", self.attribute.as_ref())?;
        if let Some(v) = &self.id {
            put_field(&mut m, "id", DfuNbt::string(v.as_str()));
        }
        if self.amount != DoubleBounds::default() {
            put_field(&mut m, "amount", self.amount.to_dfu()?);
        }
        if let Some(v) = self.operation {
            put_field(&mut m, "operation", DfuNbt::string(attr_op_name(v)));
        }
        if let Some(v) = self.slot {
            put_field(&mut m, "slot", DfuNbt::string(slot_group_name(v)));
        }
        Ok(DfuNbt::Compound(m))
    }
    fn from_predicate(v: DfuNbt, _d: usize) -> ProtocolResult<Self> {
        let mut m = v.into_map()?;
        let result = Self {
            attribute: take_named(&mut m, "attribute")?,
            id: take_field(&mut m, "id").map(DfuNbt::into_id).transpose()?,
            amount: take_field(&mut m, "amount")
                .map(DoubleBounds::from_dfu)
                .transpose()?
                .unwrap_or_default(),
            operation: take_field(&mut m, "operation")
                .map(|v| attr_op_parse(&v.into_scalar()?))
                .transpose()?,
            slot: take_field(&mut m, "slot")
                .map(|v| slot_group_parse(&v.into_scalar()?))
                .transpose()?,
        };
        strict_fields(&m)?;
        Ok(result)
    }
}
/// Actual 15 data_component_predicate_type registrations plus AnyValue presence
/// predicates on all 122 data_component_type registrations (`DataComponentPredicate.Type`:
/// `Either<DataComponentPredicate.Type, DataComponentType>`). Registry names
/// remain resource names, not substituted numeric IDs or opaque compound payloads.
#[derive(Debug, Clone, PartialEq)]
pub enum ComponentPredicate {
    Damage {
        durability: IntBounds,
        damage: IntBounds,
    },
    Enchantments(Vec<EnchantmentPredicate>),
    StoredEnchantments(Vec<EnchantmentPredicate>),
    PotionContents {
        potions: Option<NamedHolderSet>,
        effects: Option<CollectionPredicate<MobEffectsPredicate>>,
    },
    CustomData(ComponentNbtPredicate),
    Container {
        items: Option<CollectionPredicate<ItemPredicate>>,
    },
    BundleContents {
        items: Option<CollectionPredicate<ItemPredicate>>,
    },
    FireworkExplosion(FireworkPredicate),
    Fireworks {
        explosions: Option<CollectionPredicate<FireworkPredicate>>,
        flight_duration: IntBounds,
    },
    WritableBookContent {
        pages: Option<CollectionPredicate<WritablePagePredicate>>,
    },
    WrittenBookContent {
        pages: Option<CollectionPredicate<WrittenPagePredicate>>,
        author: Option<JavaString>,
        title: Option<JavaString>,
        generation: IntBounds,
        resolved: Option<bool>,
    },
    AttributeModifiers {
        modifiers: Option<CollectionPredicate<AttributeEntryPredicate>>,
    },
    Trim {
        material: Option<NamedHolderSet>,
        pattern: Option<NamedHolderSet>,
    },
    JukeboxPlayable {
        song: Option<NamedHolderSet>,
    },
    VillagerVariant(NamedHolderSet),
    AnyValue(i32),
}
impl ComponentPredicate {
    pub fn id(&self) -> i32 {
        match self {
            Self::Damage { .. } => 0,
            Self::Enchantments(_) => 1,
            Self::StoredEnchantments(_) => 2,
            Self::PotionContents { .. } => 3,
            Self::CustomData(_) => 4,
            Self::Container { .. } => 5,
            Self::BundleContents { .. } => 6,
            Self::FireworkExplosion(_) => 7,
            Self::Fireworks { .. } => 8,
            Self::WritableBookContent { .. } => 9,
            Self::WrittenBookContent { .. } => 10,
            Self::AttributeModifiers { .. } => 11,
            Self::Trim { .. } => 12,
            Self::JukeboxPlayable { .. } => 13,
            Self::VillagerVariant(_) => 14,
            Self::AnyValue(id) => *id,
        }
    }
    pub fn is_any_value(&self) -> bool {
        matches!(self, Self::AnyValue(_))
    }
    fn dedup_key(&self) -> ProtocolResult<(bool, i32)> {
        match self {
            Self::AnyValue(id) => {
                if !(0..=121).contains(id) {
                    return Err(invalid("data component type", *id));
                }
                Ok((true, *id))
            }
            _ => Ok((false, self.id())),
        }
    }
    fn name(&self) -> ProtocolResult<&'static str> {
        match self {
            Self::AnyValue(id) => DATA_COMPONENT_TYPE_NAMES
                .get(*id as usize)
                .copied()
                .ok_or_else(|| invalid("data component type", *id)),
            _ => Ok(PREDICATE_NAMES[self.id() as usize]),
        }
    }
    pub(super) fn to_dfu(&self, d: usize) -> ProtocolResult<DfuNbt> {
        rich_depth(d)?;
        let mut m = BTreeMap::new();
        match self {
            Self::Damage { durability, damage } => {
                put_bounds(&mut m, "durability", durability)?;
                put_bounds(&mut m, "damage", damage)?;
            }
            Self::Enchantments(v) | Self::StoredEnchantments(v) => {
                if v.len() > MAX_LIST {
                    return Err(rich_err("enchantment predicate limit"));
                }
                return Ok(DfuNbt::List(
                    v.iter()
                        .map(|x| x.to_predicate(d + 1))
                        .collect::<ProtocolResult<Vec<_>>>()?,
                ));
            }
            Self::PotionContents { potions, effects } => {
                put_named(&mut m, "potions", potions.as_ref())?;
                put_collection(&mut m, "effects", effects.as_ref(), d)?;
            }
            Self::CustomData(v) => return v.to_persistent(),
            Self::Container { items } | Self::BundleContents { items } => {
                put_collection(&mut m, "items", items.as_ref(), d)?
            }
            Self::FireworkExplosion(v) => return v.to_predicate(d + 1),
            Self::Fireworks {
                explosions,
                flight_duration,
            } => {
                put_collection(&mut m, "explosions", explosions.as_ref(), d)?;
                put_bounds(&mut m, "flight_duration", flight_duration)?;
            }
            Self::WritableBookContent { pages } => {
                put_collection(&mut m, "pages", pages.as_ref(), d)?
            }
            Self::WrittenBookContent {
                pages,
                author,
                title,
                generation,
                resolved,
            } => {
                put_collection(&mut m, "pages", pages.as_ref(), d)?;
                if let Some(v) = author {
                    put_field(&mut m, "author", DfuNbt::String(v.clone()));
                }
                if let Some(v) = title {
                    put_field(&mut m, "title", DfuNbt::String(v.clone()));
                }
                put_bounds(&mut m, "generation", generation)?;
                if let Some(v) = resolved {
                    put_field(&mut m, "resolved", DfuNbt::Byte(i8::from(*v)));
                }
            }
            Self::AttributeModifiers { modifiers } => {
                put_collection(&mut m, "modifiers", modifiers.as_ref(), d)?
            }
            Self::Trim { material, pattern } => {
                put_named(&mut m, "material", material.as_ref())?;
                put_named(&mut m, "pattern", pattern.as_ref())?;
            }
            Self::JukeboxPlayable { song } => put_named(&mut m, "song", song.as_ref())?,
            Self::VillagerVariant(v) => return v.to_dfu(),
            Self::AnyValue(id) => {
                if !(0..=121).contains(id) {
                    return Err(invalid("data component type", *id));
                }
            }
        };
        Ok(DfuNbt::Compound(m))
    }
    pub(super) fn from_dfu(id: i32, v: DfuNbt, d: usize) -> ProtocolResult<Self> {
        rich_depth(d)?;
        if id == 1 || id == 2 {
            let values = v.into_list()?;
            if values.len() > MAX_LIST {
                return Err(rich_err("enchantment predicate limit"));
            }
            let values = values
                .into_iter()
                .map(|v| EnchantmentPredicate::from_predicate(v, d + 1))
                .collect::<ProtocolResult<Vec<_>>>()?;
            return Ok(if id == 1 {
                Self::Enchantments(values)
            } else {
                Self::StoredEnchantments(values)
            });
        }
        if id == 4 {
            return Ok(Self::CustomData(ComponentNbtPredicate::from_persistent(v)?));
        }
        if id == 7 {
            return Ok(Self::FireworkExplosion(FireworkPredicate::from_predicate(
                v,
                d + 1,
            )?));
        }
        if id == 14 {
            return Ok(Self::VillagerVariant(NamedHolderSet::from_dfu(v)?));
        }
        let mut m = v.into_map()?;
        let out = match id {
            0 => Self::Damage {
                durability: take_bounds(&mut m, "durability")?,
                damage: take_bounds(&mut m, "damage")?,
            },
            3 => Self::PotionContents {
                potions: take_named(&mut m, "potions")?,
                effects: take_collection(&mut m, "effects", d)?,
            },
            5 => Self::Container {
                items: take_collection(&mut m, "items", d)?,
            },
            6 => Self::BundleContents {
                items: take_collection(&mut m, "items", d)?,
            },
            8 => Self::Fireworks {
                explosions: take_collection(&mut m, "explosions", d)?,
                flight_duration: take_bounds(&mut m, "flight_duration")?,
            },
            9 => Self::WritableBookContent {
                pages: take_collection(&mut m, "pages", d)?,
            },
            10 => Self::WrittenBookContent {
                pages: take_collection(&mut m, "pages", d)?,
                author: take_field(&mut m, "author")
                    .map(DfuNbt::into_string)
                    .transpose()?,
                title: take_field(&mut m, "title")
                    .map(DfuNbt::into_string)
                    .transpose()?,
                generation: take_bounds(&mut m, "generation")?,
                resolved: dbool(&mut m, "resolved")?,
            },
            11 => Self::AttributeModifiers {
                modifiers: take_collection(&mut m, "modifiers", d)?,
            },
            12 => Self::Trim {
                material: take_named(&mut m, "material")?,
                pattern: take_named(&mut m, "pattern")?,
            },
            13 => Self::JukeboxPlayable {
                song: take_named(&mut m, "song")?,
            },
            n => return Err(invalid("data component predicate type", n)),
        };
        strict_fields(&m)?;
        Ok(out)
    }
    fn from_any_value_dfu(id: i32, v: DfuNbt, d: usize) -> ProtocolResult<Self> {
        rich_depth(d)?;
        if !(0..=121).contains(&id) {
            return Err(invalid("data component type", id));
        }
        let m = v.into_map()?;
        strict_fields(&m)?;
        Ok(Self::AnyValue(id))
    }
    pub(super) fn write_at(&self, out: &mut BytesMut, d: usize) -> ProtocolResult<()> {
        match self {
            Self::AnyValue(id) => {
                if !(0..=121).contains(id) {
                    return Err(invalid("data component type", *id));
                }
                out.put_u8(0);
                write_varint(*id, out);
                DfuNbt::Compound(BTreeMap::new()).write_network(out)
            }
            _ => {
                out.put_u8(1);
                write_varint(self.id(), out);
                self.to_dfu(d + 1)?.write_network(out)
            }
        }
    }
    pub(super) fn read_at(r: &mut PacketReader<'_>, d: usize) -> ProtocolResult<Self> {
        if r.read_bool()? {
            let id = r.read_varint()?;
            if !(0..=14).contains(&id) {
                return Err(invalid("data component predicate type", id));
            }
            Self::from_dfu(id, DfuNbt::read_network(r)?, d + 1)
        } else {
            let id = r.read_varint()?;
            if !(0..=121).contains(&id) {
                return Err(invalid("data component type", id));
            }
            Self::from_any_value_dfu(id, DfuNbt::read_network(r)?, d + 1)
        }
    }
}
pub(super) fn unique_predicate_keys(
    predicates: &[ComponentPredicate],
    field: &'static str,
) -> ProtocolResult<()> {
    let mut seen = BTreeSet::new();
    for p in predicates {
        let key = p.dedup_key()?;
        if !seen.insert(key) {
            return Err(invalid(field, key.1));
        }
    }
    Ok(())
}
pub(super) const PREDICATE_NAMES: [&str; 15] = [
    "minecraft:damage",
    "minecraft:enchantments",
    "minecraft:stored_enchantments",
    "minecraft:potion_contents",
    "minecraft:custom_data",
    "minecraft:container",
    "minecraft:bundle_contents",
    "minecraft:firework_explosion",
    "minecraft:fireworks",
    "minecraft:writable_book_content",
    "minecraft:written_book_content",
    "minecraft:attribute_modifiers",
    "minecraft:trim",
    "minecraft:jukebox_playable",
    "minecraft:villager/variant",
];
pub(super) const DATA_COMPONENT_TYPE_NAMES: [&str; 122] = [
    "minecraft:custom_data",
    "minecraft:max_stack_size",
    "minecraft:max_damage",
    "minecraft:damage",
    "minecraft:unbreakable",
    "minecraft:use_effects",
    "minecraft:custom_name",
    "minecraft:minimum_attack_charge",
    "minecraft:damage_type",
    "minecraft:item_name",
    "minecraft:item_model",
    "minecraft:lore",
    "minecraft:rarity",
    "minecraft:enchantments",
    "minecraft:can_place_on",
    "minecraft:can_break",
    "minecraft:attribute_modifiers",
    "minecraft:custom_model_data",
    "minecraft:tooltip_display",
    "minecraft:repair_cost",
    "minecraft:creative_slot_lock",
    "minecraft:enchantment_glint_override",
    "minecraft:intangible_projectile",
    "minecraft:food",
    "minecraft:consumable",
    "minecraft:use_remainder",
    "minecraft:use_cooldown",
    "minecraft:damage_resistant",
    "minecraft:tool",
    "minecraft:weapon",
    "minecraft:attack_range",
    "minecraft:enchantable",
    "minecraft:equippable",
    "minecraft:repairable",
    "minecraft:glider",
    "minecraft:tooltip_style",
    "minecraft:death_protection",
    "minecraft:blocks_attacks",
    "minecraft:piercing_weapon",
    "minecraft:kinetic_weapon",
    "minecraft:attack_animation",
    "minecraft:interact_animation",
    "minecraft:additional_trade_cost",
    "minecraft:block_transformer",
    "minecraft:villager_food",
    "minecraft:stored_enchantments",
    "minecraft:dye",
    "minecraft:dyed_color",
    "minecraft:map_id",
    "minecraft:map_decorations",
    "minecraft:map_post_processing",
    "minecraft:charged_projectiles",
    "minecraft:bundle_contents",
    "minecraft:potion_contents",
    "minecraft:potion_duration_scale",
    "minecraft:suspicious_stew_effects",
    "minecraft:writable_book_content",
    "minecraft:written_book_content",
    "minecraft:trim",
    "minecraft:debug_stick_state",
    "minecraft:entity_data",
    "minecraft:bucket_entity_data",
    "minecraft:block_entity_data",
    "minecraft:instrument",
    "minecraft:provides_trim_material",
    "minecraft:ominous_bottle_amplifier",
    "minecraft:jukebox_playable",
    "minecraft:provides_banner_patterns",
    "minecraft:recipes",
    "minecraft:lodestone_tracker",
    "minecraft:firework_explosion",
    "minecraft:fireworks",
    "minecraft:profile",
    "minecraft:note_block_sound",
    "minecraft:banner_patterns",
    "minecraft:base_color",
    "minecraft:pot_decorations",
    "minecraft:container",
    "minecraft:block_state",
    "minecraft:bees",
    "minecraft:sulfur_cube_content",
    "minecraft:lock",
    "minecraft:container_loot",
    "minecraft:break_sound",
    "minecraft:compostable",
    "minecraft:cooking_fuel",
    "minecraft:brewing_fuel",
    "minecraft:mob_visibility",
    "minecraft:villager/variant",
    "minecraft:wolf/variant",
    "minecraft:wolf/sound_variant",
    "minecraft:wolf/collar",
    "minecraft:fox/variant",
    "minecraft:salmon/size",
    "minecraft:parrot/variant",
    "minecraft:tropical_fish/pattern",
    "minecraft:tropical_fish/base_color",
    "minecraft:tropical_fish/pattern_color",
    "minecraft:mooshroom/variant",
    "minecraft:rabbit/variant",
    "minecraft:pig/variant",
    "minecraft:pig/sound_variant",
    "minecraft:cow/variant",
    "minecraft:cow/sound_variant",
    "minecraft:chicken/variant",
    "minecraft:chicken/sound_variant",
    "minecraft:zombie_nautilus/variant",
    "minecraft:frog/variant",
    "minecraft:horse/variant",
    "minecraft:painting/variant",
    "minecraft:llama/variant",
    "minecraft:axolotl/variant",
    "minecraft:cat/variant",
    "minecraft:cat/sound_variant",
    "minecraft:cat/collar",
    "minecraft:sheep/color",
    "minecraft:shulker/color",
    "minecraft:provides_pottery_pattern",
    "minecraft:sign_text_front",
    "minecraft:sign_text_back",
    "minecraft:waxed",
    "minecraft:cushion/color",
];
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DataComponentMatchers {
    pub exact: DataComponentExactPredicate,
    pub partial: Vec<ComponentPredicate>,
}
impl DataComponentMatchers {
    pub(super) fn write_at(&self, out: &mut BytesMut, d: usize) -> ProtocolResult<()> {
        check_component_depth(d)?;
        unique_ids(
            self.exact.components.iter().map(DataComponent::id),
            "exact predicate components",
        )?;
        put_vec(out, &self.exact.components, MAX_PATCH, |w, v| {
            write_varint(v.id(), w);
            v.write_payload_at(w, d + 1)
        })?;
        unique_predicate_keys(&self.partial, "partial predicate IDs")?;
        put_vec(out, &self.partial, 64, |w, v| v.write_at(w, d + 1))
    }
    pub(super) fn read_at(r: &mut PacketReader<'_>, d: usize) -> ProtocolResult<Self> {
        check_component_depth(d)?;
        let components = read_vec(r, MAX_PATCH, |r| {
            let id = read_nonnegative(r, "exact predicate component ID")?;
            DataComponent::read_payload_at(id, r, d + 1)
        })?;
        unique_ids(
            components.iter().map(DataComponent::id),
            "exact predicate components",
        )?;
        let partial = read_vec(r, 64, |r| ComponentPredicate::read_at(r, d + 1))?;
        unique_predicate_keys(&partial, "partial predicate IDs")?;
        Ok(Self {
            exact: DataComponentExactPredicate { components },
            partial,
        })
    }
}
/// Persistent ItemPredicate has semantic data-matchers, not a binary DCP
/// shoved into a compound. Exact persistent value subset uses
/// PersistentComponentValue, disallowing tombstones in exact predicates.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ItemPredicate {
    pub items: Option<NamedHolderSet>,
    pub count: IntBounds,
    pub components: Vec<PersistentComponentValue>,
    pub predicates: Vec<ComponentPredicate>,
}
impl PredicateDfu for ItemPredicate {
    fn to_predicate(&self, d: usize) -> ProtocolResult<DfuNbt> {
        rich_depth(d)?;
        let mut m = BTreeMap::new();
        put_named(&mut m, "items", self.items.as_ref())?;
        put_bounds(&mut m, "count", &self.count)?;
        if !self.components.is_empty() {
            put_field(
                &mut m,
                "components",
                PersistentComponentPatch::fields_to_dfu(&self.components, &[], d + 1)?,
            );
        }
        if !self.predicates.is_empty() {
            unique_predicate_keys(&self.predicates, "persistent predicate IDs")?;
            let mut pm = BTreeMap::new();
            let mut seen_names = BTreeSet::new();
            for p in &self.predicates {
                let name = p.name()?;
                if !seen_names.insert(name) {
                    return Err(rich_err("duplicate persistent predicate name"));
                }
                put_field(&mut pm, name, p.to_dfu(d + 1)?);
            }
            put_field(&mut m, "predicates", DfuNbt::Compound(pm));
        }
        Ok(DfuNbt::Compound(m))
    }
    fn from_predicate(v: DfuNbt, d: usize) -> ProtocolResult<Self> {
        rich_depth(d)?;
        let mut m = v.into_map()?;
        let items = take_named(&mut m, "items")?;
        let count = take_bounds(&mut m, "count")?;
        let components = if let Some(v) = take_field(&mut m, "components") {
            let patch = PersistentComponentPatch::from_dfu(v, d + 1)?;
            if !patch.removed.is_empty() {
                return Err(rich_err("removal in exact item predicate"));
            }
            patch.values
        } else {
            Vec::new()
        };
        let mut predicates = Vec::new();
        if let Some(v) = take_field(&mut m, "predicates") {
            let fields = v.into_map()?;
            for (key, v) in fields {
                let key = Identifier::parse(&key.to_scalar_string()?)?;
                if let Some(id) = PREDICATE_NAMES
                    .iter()
                    .position(|&name| name == key.as_str())
                {
                    predicates.push(ComponentPredicate::from_dfu(id as i32, v, d + 1)?);
                } else if let Some(id) = DATA_COMPONENT_TYPE_NAMES
                    .iter()
                    .position(|&name| name == key.as_str())
                {
                    predicates.push(ComponentPredicate::from_any_value_dfu(id as i32, v, d + 1)?);
                } else {
                    return Err(rich_err("unknown persistent component predicate"));
                }
            }
            unique_predicate_keys(&predicates, "persistent predicate IDs")?;
        }
        strict_fields(&m)?;
        Ok(Self {
            items,
            count,
            components,
            predicates,
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct LockCode(pub ItemPredicate);
impl LockCode {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.0.to_predicate(0)?.write_network(out)
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self(ItemPredicate::from_predicate(
            DfuNbt::read_network(r)?,
            0,
        )?))
    }
}
/// StatePropertiesPredicate.PropertyMatcher: string name and Either
/// (true exact string, false optional minimum + maximum strings).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropertyValueMatcher {
    Exact(String),
    Range {
        min: Option<String>,
        max: Option<String>,
    },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyMatcher {
    pub name: String,
    pub value: PropertyValueMatcher,
}
impl PropertyMatcher {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        put_string(out, &self.name, DEFAULT_MAX_STRING_CHARS)?;
        match &self.value {
            PropertyValueMatcher::Exact(v) => {
                out.put_u8(1);
                put_string(out, v, DEFAULT_MAX_STRING_CHARS)
            }
            PropertyValueMatcher::Range { min, max } => {
                out.put_u8(0);
                put_opt(out, min.as_ref(), |w, v| {
                    put_string(w, v, DEFAULT_MAX_STRING_CHARS)
                })?;
                put_opt(out, max.as_ref(), |w, v| {
                    put_string(w, v, DEFAULT_MAX_STRING_CHARS)
                })
            }
        }
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let name = r.read_string(DEFAULT_MAX_STRING_CHARS)?;
        let value = if r.read_bool()? {
            PropertyValueMatcher::Exact(r.read_string(DEFAULT_MAX_STRING_CHARS)?)
        } else {
            PropertyValueMatcher::Range {
                min: r.read_option(|r| r.read_string(DEFAULT_MAX_STRING_CHARS))?,
                max: r.read_option(|r| r.read_string(DEFAULT_MAX_STRING_CHARS))?,
            }
        };
        Ok(Self { name, value })
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatePropertiesPredicate {
    pub properties: Vec<PropertyMatcher>,
}
impl StatePropertiesPredicate {
    fn validate(&self) -> ProtocolResult<()> {
        let mut seen = BTreeSet::new();
        for v in &self.properties {
            if v.name.is_empty() || !seen.insert(v.name.as_str()) {
                return Err(rich_err("empty/duplicate state property"));
            }
        }
        Ok(())
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.validate()?;
        put_vec(out, &self.properties, MAX_LIST, |w, v| v.write(w))
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let v = Self {
            properties: read_vec(r, MAX_LIST, PropertyMatcher::read)?,
        };
        v.validate()?;
        Ok(v)
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct BlockPredicate {
    pub blocks: Option<HolderSet>,
    pub state: Option<StatePropertiesPredicate>,
    pub nbt: Option<ComponentNbtPredicate>,
    pub components: DataComponentMatchers,
}
impl BlockPredicate {
    pub(super) fn write_at(&self, out: &mut BytesMut, d: usize) -> ProtocolResult<()> {
        check_component_depth(d)?;
        put_opt(out, self.blocks.as_ref(), |w, v| v.write(w))?;
        put_opt(out, self.state.as_ref(), |w, v| v.write(w))?;
        put_opt(out, self.nbt.as_ref(), |w, v| v.write(w))?;
        self.components.write_at(out, d + 1)
    }
    pub(super) fn read_at(r: &mut PacketReader<'_>, d: usize) -> ProtocolResult<Self> {
        check_component_depth(d)?;
        Ok(Self {
            blocks: r.read_option(HolderSet::read)?,
            state: r.read_option(StatePropertiesPredicate::read)?,
            nbt: r.read_option(ComponentNbtPredicate::read)?,
            components: DataComponentMatchers::read_at(r, d + 1)?,
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct AdventureModePredicate {
    pub predicates: Vec<BlockPredicate>,
}
impl AdventureModePredicate {
    pub(super) fn write_at(&self, out: &mut BytesMut, d: usize) -> ProtocolResult<()> {
        check_component_depth(d)?;
        put_vec(out, &self.predicates, MAX_LIST, |w, v| v.write_at(w, d + 1))
    }
    pub(super) fn read_at(r: &mut PacketReader<'_>, d: usize) -> ProtocolResult<Self> {
        check_component_depth(d)?;
        Ok(Self {
            predicates: read_vec(r, MAX_LIST, |r| BlockPredicate::read_at(r, d + 1))?,
        })
    }
}
