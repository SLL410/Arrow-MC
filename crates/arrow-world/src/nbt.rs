#![forbid(unsafe_code)]
//! Deterministic typed NBT. Unlike JSON, all numeric widths and IEEE bits
//! survive the binary codecs. Compound ordering is canonical by key.

use std::collections::{BTreeMap, btree_map::Entry};

use arrow_protocol::nbt::{
    NbtCompound, NbtTag, TAG_BYTE, TAG_BYTE_ARRAY, TAG_COMPOUND, TAG_DOUBLE, TAG_END, TAG_FLOAT,
    TAG_INT, TAG_INT_ARRAY, TAG_LIST, TAG_LONG, TAG_LONG_ARRAY, TAG_SHORT, TAG_STRING,
};
use serde_json::{Number, Value};

pub const MAX_NBT_DEPTH: usize = 512;
pub const MAX_NBT_ELEMENTS: usize = 4_194_304;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TypedNbtError {
    #[error("truncated NBT input")]
    Truncated,
    #[error("trailing bytes after NBT root")]
    TrailingBytes,
    #[error("unknown NBT tag {0}")]
    UnknownTag(u8),
    #[error("expected NBT compound root, got tag {0}")]
    InvalidRootTag(u8),
    #[error("NBT nesting depth limit exceeded")]
    DepthLimit,
    #[error("NBT element limit exceeded")]
    ElementLimit,
    #[error("invalid UTF-8 in NBT string")]
    InvalidUtf8,
    #[error("NBT string byte length exceeds u16")]
    StringTooLong,
    #[error("negative NBT array or list length {0}")]
    InvalidLength(i32),
    #[error("incompatible NBT list element type")]
    InvalidListType,
    #[error("duplicate NBT compound key {0:?}")]
    DuplicateKey(String),
    #[error("unsupported or nonfinite legacy JSON value")]
    UnsupportedJson,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypedNbtValue {
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    FloatBits(u32),
    DoubleBits(u64),
    ByteArray(Vec<i8>),
    String(String),
    List(TypedNbtList),
    Compound(TypedNbtCompound),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypedNbtList {
    Empty,
    Byte(Vec<i8>),
    Short(Vec<i16>),
    Int(Vec<i32>),
    Long(Vec<i64>),
    FloatBits(Vec<u32>),
    DoubleBits(Vec<u64>),
    ByteArray(Vec<Vec<i8>>),
    String(Vec<String>),
    List(Vec<TypedNbtList>),
    Compound(Vec<TypedNbtCompound>),
    IntArray(Vec<Vec<i32>>),
    LongArray(Vec<Vec<i64>>),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TypedNbtCompound(BTreeMap<String, TypedNbtValue>);

impl TypedNbtCompound {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn insert(
        &mut self,
        key: impl Into<String>,
        value: TypedNbtValue,
    ) -> Option<TypedNbtValue> {
        self.0.insert(key.into(), value)
    }
    pub fn get(&self, key: &str) -> Option<&TypedNbtValue> {
        self.0.get(key)
    }
    pub fn remove(&mut self, key: &str) -> Option<TypedNbtValue> {
        self.0.remove(key)
    }
    pub fn iter(&self) -> impl Iterator<Item = (&str, &TypedNbtValue)> {
        self.0.iter().map(|(key, value)| (key.as_str(), value))
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn entries(&self) -> &BTreeMap<String, TypedNbtValue> {
        &self.0
    }

    pub fn encode_named(&self, root_name: &str) -> Result<Vec<u8>, TypedNbtError> {
        let mut writer = Writer::new();
        writer.string(root_name)?;
        writer.compound(self, 0)?;
        Ok(writer.out)
    }
    pub fn decode_named(bytes: &[u8]) -> Result<(String, Self), TypedNbtError> {
        let mut reader = Reader::root(bytes)?;
        let name = reader.string()?;
        let compound = reader.compound(0)?;
        reader.finish()?;
        Ok((name, compound))
    }
    pub fn encode_network(&self) -> Result<Vec<u8>, TypedNbtError> {
        let mut writer = Writer::new();
        writer.compound(self, 0)?;
        Ok(writer.out)
    }
    pub fn decode_network(bytes: &[u8]) -> Result<Self, TypedNbtError> {
        let mut reader = Reader::root(bytes)?;
        let compound = reader.compound(0)?;
        reader.finish()?;
        Ok(compound)
    }
    /// Imports protocol compounds with exact numeric bits. Protocol lists with
    /// zero elements have no declared tag identity and become `TypedNbtList::Empty`.
    pub fn from_protocol(compound: &NbtCompound) -> Result<Self, TypedNbtError> {
        Self::from_protocol_at(compound, &mut Budget::new(), 0)
    }
    /// Exports sorted entries and exact numeric bits. Empty typed-list headers
    /// alone normalize to the protocol's untyped empty `NbtTag::List(vec![])`.
    /// Use the binary codecs when the exact empty-list header must survive.
    pub fn to_protocol(&self) -> NbtCompound {
        let mut compound = NbtCompound::with_capacity(self.len());
        for (key, value) in self.iter() {
            compound.push_unchecked(key.to_owned(), value.to_protocol());
        }
        compound
    }

    fn from_protocol_at(
        compound: &NbtCompound,
        budget: &mut Budget,
        depth: usize,
    ) -> Result<Self, TypedNbtError> {
        check_depth(depth)?;
        budget.take(compound.len())?;
        let mut result = Self::new();
        for (key, value) in compound.entries() {
            check_string(key)?;
            match result.0.entry(key.clone()) {
                Entry::Occupied(_) => return Err(TypedNbtError::DuplicateKey(key.clone())),
                Entry::Vacant(slot) => {
                    slot.insert(TypedNbtValue::from_protocol_at(value, budget, depth + 1)?);
                }
            }
        }
        Ok(result)
    }
    fn diagnostic(&self) -> Value {
        Value::Object(
            self.iter()
                .map(|(k, v)| (k.to_owned(), v.to_json_diagnostic()))
                .collect(),
        )
    }
}

impl TypedNbtValue {
    fn tag_id(&self) -> u8 {
        match self {
            Self::Byte(_) => TAG_BYTE,
            Self::Short(_) => TAG_SHORT,
            Self::Int(_) => TAG_INT,
            Self::Long(_) => TAG_LONG,
            Self::FloatBits(_) => TAG_FLOAT,
            Self::DoubleBits(_) => TAG_DOUBLE,
            Self::ByteArray(_) => TAG_BYTE_ARRAY,
            Self::String(_) => TAG_STRING,
            Self::List(_) => TAG_LIST,
            Self::Compound(_) => TAG_COMPOUND,
            Self::IntArray(_) => TAG_INT_ARRAY,
            Self::LongArray(_) => TAG_LONG_ARRAY,
        }
    }
    /// Imports a protocol tag; untyped empty protocol lists become
    /// `TypedNbtList::Empty`. Invalid heterogeneous lists are rejected.
    pub fn from_protocol(tag: &NbtTag) -> Result<Self, TypedNbtError> {
        Self::from_protocol_at(tag, &mut Budget::new(), 0)
    }
    fn from_protocol_at(
        tag: &NbtTag,
        budget: &mut Budget,
        depth: usize,
    ) -> Result<Self, TypedNbtError> {
        check_depth(depth)?;
        Ok(match tag {
            NbtTag::Byte(v) => Self::Byte(*v),
            NbtTag::Short(v) => Self::Short(*v),
            NbtTag::Int(v) => Self::Int(*v),
            NbtTag::Long(v) => Self::Long(*v),
            NbtTag::Float(v) => Self::FloatBits(v.to_bits()),
            NbtTag::Double(v) => Self::DoubleBits(v.to_bits()),
            NbtTag::ByteArray(v) => Self::ByteArray(budget.copy_array(v)?),
            NbtTag::IntArray(v) => Self::IntArray(budget.copy_array(v)?),
            NbtTag::LongArray(v) => Self::LongArray(budget.copy_array(v)?),
            NbtTag::String(v) => {
                check_string(v)?;
                Self::String(v.clone())
            }
            NbtTag::Compound(v) => {
                Self::Compound(TypedNbtCompound::from_protocol_at(v, budget, depth)?)
            }
            NbtTag::List(v) => {
                budget.take(v.len())?;
                Self::List(TypedNbtList::from_values(
                    v.iter()
                        .map(|item| Self::from_protocol_at(item, budget, depth + 1)),
                )?)
            }
        })
    }
    /// Preserves exact numeric bits. The protocol has no declared element ID
    /// for an empty list, so only that identity normalizes on export.
    pub fn to_protocol(&self) -> NbtTag {
        match self {
            Self::Byte(v) => NbtTag::Byte(*v),
            Self::Short(v) => NbtTag::Short(*v),
            Self::Int(v) => NbtTag::Int(*v),
            Self::Long(v) => NbtTag::Long(*v),
            Self::FloatBits(v) => NbtTag::Float(f32::from_bits(*v)),
            Self::DoubleBits(v) => NbtTag::Double(f64::from_bits(*v)),
            Self::ByteArray(v) => NbtTag::ByteArray(v.clone()),
            Self::String(v) => NbtTag::String(v.clone()),
            Self::Compound(v) => NbtTag::Compound(v.to_protocol()),
            Self::List(v) => NbtTag::List(v.to_protocol_items()),
            Self::IntArray(v) => NbtTag::IntArray(v.clone()),
            Self::LongArray(v) => NbtTag::LongArray(v.clone()),
        }
    }

    pub fn from_legacy_json(value: &Value) -> Result<Self, TypedNbtError> {
        Self::from_json_at(value, &mut Budget::new(), 0)
    }
    fn from_json_at(
        value: &Value,
        budget: &mut Budget,
        depth: usize,
    ) -> Result<Self, TypedNbtError> {
        check_depth(depth)?;
        Ok(match value {
            Value::Null => return Err(TypedNbtError::UnsupportedJson),
            Value::Bool(v) => Self::Byte(if *v { 1 } else { 0 }),
            Value::Number(v) => {
                if let Some(i) = v.as_i64() {
                    i32::try_from(i).map_or(Self::Long(i), Self::Int)
                } else if v.as_u64().is_some() {
                    return Err(TypedNbtError::UnsupportedJson);
                } else {
                    let f = v
                        .as_f64()
                        .filter(|f| f.is_finite())
                        .ok_or(TypedNbtError::UnsupportedJson)?;
                    Self::DoubleBits(f.to_bits())
                }
            }
            Value::String(v) => {
                check_string(v)?;
                Self::String(v.clone())
            }
            Value::Array(v) => {
                budget.take(v.len())?;
                Self::List(TypedNbtList::from_values(
                    v.iter()
                        .map(|item| Self::from_json_at(item, budget, depth + 1)),
                )?)
            }
            Value::Object(v) => {
                budget.take(v.len())?;
                let mut compound = TypedNbtCompound::new();
                for (key, value) in v {
                    check_string(key)?;
                    let _ =
                        compound.insert(key.clone(), Self::from_json_at(value, budget, depth + 1)?);
                }
                Self::Compound(compound)
            }
        })
    }
    /// Human-readable diagnostic only, not a lossless JSON interchange format.
    /// Nonfinite values show their exact bits explicitly instead of becoming null.
    pub fn to_json_diagnostic(&self) -> Value {
        match self {
            Self::Byte(v) => Value::from(*v),
            Self::Short(v) => Value::from(*v),
            Self::Int(v) => Value::from(*v),
            Self::Long(v) => Value::from(*v),
            Self::FloatBits(v) => float_json(*v),
            Self::DoubleBits(v) => double_json(*v),
            Self::String(v) => Value::String(v.clone()),
            Self::Compound(v) => v.diagnostic(),
            Self::List(v) => v.diagnostic(),
            Self::ByteArray(v) => json_array(v, |x| Value::from(*x)),
            Self::IntArray(v) => json_array(v, |x| Value::from(*x)),
            Self::LongArray(v) => json_array(v, |x| Value::from(*x)),
        }
    }
}

impl TypedNbtList {
    fn kind_len(&self) -> (u8, usize) {
        match self {
            Self::Empty => (TAG_END, 0),
            Self::Byte(v) => (TAG_BYTE, v.len()),
            Self::Short(v) => (TAG_SHORT, v.len()),
            Self::Int(v) => (TAG_INT, v.len()),
            Self::Long(v) => (TAG_LONG, v.len()),
            Self::FloatBits(v) => (TAG_FLOAT, v.len()),
            Self::DoubleBits(v) => (TAG_DOUBLE, v.len()),
            Self::ByteArray(v) => (TAG_BYTE_ARRAY, v.len()),
            Self::String(v) => (TAG_STRING, v.len()),
            Self::List(v) => (TAG_LIST, v.len()),
            Self::Compound(v) => (TAG_COMPOUND, v.len()),
            Self::IntArray(v) => (TAG_INT_ARRAY, v.len()),
            Self::LongArray(v) => (TAG_LONG_ARRAY, v.len()),
        }
    }
    /// Move homogeneous values into a typed vector without a second untyped
    /// vector allocation. Every incompatible variant fails, never gets wrapped.
    fn from_values(
        mut values: impl Iterator<Item = Result<TypedNbtValue, TypedNbtError>>,
    ) -> Result<Self, TypedNbtError> {
        let Some(first) = values.next() else {
            return Ok(Self::Empty);
        };
        macro_rules! gather {
            ($variant:ident, $first:expr) => {{
                let mut items = vec![$first];
                for item in values {
                    match item? {
                        TypedNbtValue::$variant(v) => items.push(v),
                        _ => return Err(TypedNbtError::InvalidListType),
                    }
                }
                Self::$variant(items)
            }};
        }
        Ok(match first? {
            TypedNbtValue::Byte(v) => gather!(Byte, v),
            TypedNbtValue::Short(v) => gather!(Short, v),
            TypedNbtValue::Int(v) => gather!(Int, v),
            TypedNbtValue::Long(v) => gather!(Long, v),
            TypedNbtValue::FloatBits(v) => gather!(FloatBits, v),
            TypedNbtValue::DoubleBits(v) => gather!(DoubleBits, v),
            TypedNbtValue::ByteArray(v) => gather!(ByteArray, v),
            TypedNbtValue::String(v) => gather!(String, v),
            TypedNbtValue::List(v) => gather!(List, v),
            TypedNbtValue::Compound(v) => gather!(Compound, v),
            TypedNbtValue::IntArray(v) => gather!(IntArray, v),
            TypedNbtValue::LongArray(v) => gather!(LongArray, v),
        })
    }
    fn to_protocol_items(&self) -> Vec<NbtTag> {
        // The existing protocol List(Vec<NbtTag>) has no declared type for
        // zero elements; use the typed binary codecs to retain that header.
        match self {
            Self::Empty => Vec::new(),
            Self::Byte(v) => v.iter().copied().map(NbtTag::Byte).collect(),
            Self::Short(v) => v.iter().copied().map(NbtTag::Short).collect(),
            Self::Int(v) => v.iter().copied().map(NbtTag::Int).collect(),
            Self::Long(v) => v.iter().copied().map(NbtTag::Long).collect(),
            Self::FloatBits(v) => v
                .iter()
                .map(|x| NbtTag::Float(f32::from_bits(*x)))
                .collect(),
            Self::DoubleBits(v) => v
                .iter()
                .map(|x| NbtTag::Double(f64::from_bits(*x)))
                .collect(),
            Self::ByteArray(v) => v.iter().cloned().map(NbtTag::ByteArray).collect(),
            Self::String(v) => v.iter().cloned().map(NbtTag::String).collect(),
            Self::List(v) => v
                .iter()
                .map(|x| NbtTag::List(x.to_protocol_items()))
                .collect(),
            Self::Compound(v) => v
                .iter()
                .map(|x| NbtTag::Compound(x.to_protocol()))
                .collect(),
            Self::IntArray(v) => v.iter().cloned().map(NbtTag::IntArray).collect(),
            Self::LongArray(v) => v.iter().cloned().map(NbtTag::LongArray).collect(),
        }
    }
    fn diagnostic(&self) -> Value {
        match self {
            Self::Empty => Value::Array(Vec::new()),
            Self::Byte(v) => json_array(v, |x| Value::from(*x)),
            Self::Short(v) => json_array(v, |x| Value::from(*x)),
            Self::Int(v) => json_array(v, |x| Value::from(*x)),
            Self::Long(v) => json_array(v, |x| Value::from(*x)),
            Self::FloatBits(v) => json_array(v, |x| float_json(*x)),
            Self::DoubleBits(v) => json_array(v, |x| double_json(*x)),
            Self::String(v) => json_array(v, |x| Value::String(x.clone())),
            Self::List(v) => json_array(v, Self::diagnostic),
            Self::Compound(v) => json_array(v, TypedNbtCompound::diagnostic),
            Self::ByteArray(v) => json_array(v, |arr| json_array(arr, |x| Value::from(*x))),
            Self::IntArray(v) => json_array(v, |arr| json_array(arr, |x| Value::from(*x))),
            Self::LongArray(v) => json_array(v, |arr| json_array(arr, |x| Value::from(*x))),
        }
    }
}

fn json_array<T>(items: &[T], f: impl FnMut(&T) -> Value) -> Value {
    Value::Array(items.iter().map(f).collect())
}
fn float_json(bits: u32) -> Value {
    Number::from_f64(f64::from(f32::from_bits(bits)))
        .map_or_else(|| Value::String(format!("f32:0x{bits:08x}")), Value::Number)
}
fn double_json(bits: u64) -> Value {
    Number::from_f64(f64::from_bits(bits)).map_or_else(
        || Value::String(format!("f64:0x{bits:016x}")),
        Value::Number,
    )
}

// One budget per root, not reset for each nested list or compound. The root
// itself is depth zero; descendants and array/list elements share its budget.
struct Budget(usize);
impl Budget {
    fn new() -> Self {
        Self(MAX_NBT_ELEMENTS)
    }
    fn take(&mut self, count: usize) -> Result<(), TypedNbtError> {
        self.0 = self
            .0
            .checked_sub(count)
            .ok_or(TypedNbtError::ElementLimit)?;
        Ok(())
    }
    fn copy_array<T: Copy>(&mut self, values: &[T]) -> Result<Vec<T>, TypedNbtError> {
        self.take(values.len())?;
        Ok(values.to_vec())
    }
}
fn check_depth(depth: usize) -> Result<(), TypedNbtError> {
    if depth > MAX_NBT_DEPTH {
        Err(TypedNbtError::DepthLimit)
    } else {
        Ok(())
    }
}
fn check_string(s: &str) -> Result<u16, TypedNbtError> {
    u16::try_from(s.len()).map_err(|_| TypedNbtError::StringTooLong)
}

struct Reader<'a> {
    input: &'a [u8],
    budget: Budget,
}
impl<'a> Reader<'a> {
    fn root(input: &'a [u8]) -> Result<Self, TypedNbtError> {
        let mut reader = Self {
            input,
            budget: Budget::new(),
        };
        let tag = reader.byte()?;
        if tag != TAG_COMPOUND {
            return Err(TypedNbtError::InvalidRootTag(tag));
        }
        Ok(reader)
    }
    fn finish(self) -> Result<(), TypedNbtError> {
        if self.input.is_empty() {
            Ok(())
        } else {
            Err(TypedNbtError::TrailingBytes)
        }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], TypedNbtError> {
        let (head, tail) = self
            .input
            .split_at_checked(n)
            .ok_or(TypedNbtError::Truncated)?;
        self.input = tail;
        Ok(head)
    }
    fn read<const N: usize>(&mut self) -> Result<[u8; N], TypedNbtError> {
        self.take(N)?
            .try_into()
            .map_err(|_| TypedNbtError::Truncated)
    }
    fn byte(&mut self) -> Result<u8, TypedNbtError> {
        Ok(u8::from_be_bytes(self.read()?))
    }
    fn string(&mut self) -> Result<String, TypedNbtError> {
        let len = usize::from(u16::from_be_bytes(self.read()?));
        let bytes = self.take(len)?;
        Ok(std::str::from_utf8(bytes)
            .map_err(|_| TypedNbtError::InvalidUtf8)?
            .to_owned())
    }
    fn count(&mut self) -> Result<usize, TypedNbtError> {
        let raw = i32::from_be_bytes(self.read()?);
        let n = usize::try_from(raw).map_err(|_| TypedNbtError::InvalidLength(raw))?;
        self.budget.take(n)?;
        Ok(n)
    }
    fn fixed<T, const N: usize>(
        &mut self,
        n: usize,
        f: impl Fn([u8; N]) -> T,
    ) -> Result<Vec<T>, TypedNbtError> {
        let size = n.checked_mul(N).ok_or(TypedNbtError::ElementLimit)?;
        Ok(self
            .take(size)?
            .as_chunks::<N>()
            .0
            .iter()
            .copied()
            .map(f)
            .collect())
    }
    fn many<T>(
        &mut self,
        n: usize,
        mut f: impl FnMut(&mut Self) -> Result<T, TypedNbtError>,
    ) -> Result<Vec<T>, TypedNbtError> {
        let mut values = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            values.push(f(self)?);
        }
        Ok(values)
    }
    fn byte_array(&mut self) -> Result<Vec<i8>, TypedNbtError> {
        let n = self.count()?;
        self.fixed(n, i8::from_be_bytes)
    }
    fn int_array(&mut self) -> Result<Vec<i32>, TypedNbtError> {
        let n = self.count()?;
        self.fixed(n, i32::from_be_bytes)
    }
    fn long_array(&mut self) -> Result<Vec<i64>, TypedNbtError> {
        let n = self.count()?;
        self.fixed(n, i64::from_be_bytes)
    }
    fn compound(&mut self, depth: usize) -> Result<TypedNbtCompound, TypedNbtError> {
        check_depth(depth)?;
        let mut compound = TypedNbtCompound::new();
        loop {
            let tag = self.byte()?;
            if tag == TAG_END {
                return Ok(compound);
            }
            if tag > TAG_LONG_ARRAY {
                return Err(TypedNbtError::UnknownTag(tag));
            }
            self.budget.take(1)?;
            let key = self.string()?;
            match compound.0.entry(key) {
                Entry::Occupied(slot) => {
                    return Err(TypedNbtError::DuplicateKey(slot.key().clone()));
                }
                Entry::Vacant(slot) => {
                    slot.insert(self.value(tag, depth + 1)?);
                }
            }
        }
    }
    fn value(&mut self, tag: u8, depth: usize) -> Result<TypedNbtValue, TypedNbtError> {
        check_depth(depth)?;
        use TypedNbtValue as V;
        Ok(match tag {
            TAG_BYTE => V::Byte(i8::from_be_bytes(self.read()?)),
            TAG_SHORT => V::Short(i16::from_be_bytes(self.read()?)),
            TAG_INT => V::Int(i32::from_be_bytes(self.read()?)),
            TAG_LONG => V::Long(i64::from_be_bytes(self.read()?)),
            TAG_FLOAT => V::FloatBits(u32::from_be_bytes(self.read()?)),
            TAG_DOUBLE => V::DoubleBits(u64::from_be_bytes(self.read()?)),
            TAG_BYTE_ARRAY => V::ByteArray(self.byte_array()?),
            TAG_STRING => V::String(self.string()?),
            TAG_LIST => V::List(self.list(depth)?),
            TAG_COMPOUND => V::Compound(self.compound(depth)?),
            TAG_INT_ARRAY => V::IntArray(self.int_array()?),
            TAG_LONG_ARRAY => V::LongArray(self.long_array()?),
            other => return Err(TypedNbtError::UnknownTag(other)),
        })
    }
    fn list(&mut self, depth: usize) -> Result<TypedNbtList, TypedNbtError> {
        let tag = self.byte()?;
        if tag > TAG_LONG_ARRAY {
            return Err(TypedNbtError::UnknownTag(tag));
        }
        let n = self.count()?;
        if n != 0 {
            check_depth(depth + 1)?;
        }
        use TypedNbtList as L;
        Ok(match tag {
            TAG_END if n == 0 => L::Empty,
            TAG_END => return Err(TypedNbtError::InvalidListType),
            TAG_BYTE => L::Byte(self.fixed(n, i8::from_be_bytes)?),
            TAG_SHORT => L::Short(self.fixed(n, i16::from_be_bytes)?),
            TAG_INT => L::Int(self.fixed(n, i32::from_be_bytes)?),
            TAG_LONG => L::Long(self.fixed(n, i64::from_be_bytes)?),
            TAG_FLOAT => L::FloatBits(self.fixed(n, u32::from_be_bytes)?),
            TAG_DOUBLE => L::DoubleBits(self.fixed(n, u64::from_be_bytes)?),
            TAG_BYTE_ARRAY => L::ByteArray(self.many(n, Self::byte_array)?),
            TAG_STRING => L::String(self.many(n, Self::string)?),
            TAG_LIST => L::List(self.many(n, |r| r.list(depth + 1))?),
            TAG_COMPOUND => L::Compound(self.many(n, |r| r.compound(depth + 1))?),
            TAG_INT_ARRAY => L::IntArray(self.many(n, Self::int_array)?),
            TAG_LONG_ARRAY => L::LongArray(self.many(n, Self::long_array)?),
            other => return Err(TypedNbtError::UnknownTag(other)),
        })
    }
}

struct Writer {
    out: Vec<u8>,
    budget: Budget,
}
impl Writer {
    fn new() -> Self {
        Self {
            out: vec![TAG_COMPOUND],
            budget: Budget::new(),
        }
    }
    fn string(&mut self, s: &str) -> Result<(), TypedNbtError> {
        self.out.extend(check_string(s)?.to_be_bytes());
        self.out.extend_from_slice(s.as_bytes());
        Ok(())
    }
    fn count(&mut self, n: usize) -> Result<(), TypedNbtError> {
        self.budget.take(n)?;
        self.out.extend(
            i32::try_from(n)
                .map_err(|_| TypedNbtError::ElementLimit)?
                .to_be_bytes(),
        );
        Ok(())
    }
    fn fixed<T, const N: usize>(&mut self, items: &[T], f: impl Fn(&T) -> [u8; N]) {
        for item in items {
            self.out.extend(f(item));
        }
    }
    fn byte_array(&mut self, v: &[i8]) -> Result<(), TypedNbtError> {
        self.count(v.len())?;
        self.fixed(v, |x| x.to_be_bytes());
        Ok(())
    }
    fn int_array(&mut self, v: &[i32]) -> Result<(), TypedNbtError> {
        self.count(v.len())?;
        self.fixed(v, |x| x.to_be_bytes());
        Ok(())
    }
    fn long_array(&mut self, v: &[i64]) -> Result<(), TypedNbtError> {
        self.count(v.len())?;
        self.fixed(v, |x| x.to_be_bytes());
        Ok(())
    }
    fn compound(&mut self, value: &TypedNbtCompound, depth: usize) -> Result<(), TypedNbtError> {
        check_depth(depth)?;
        self.budget.take(value.len())?;
        for (name, tag) in value.iter() {
            self.out.push(tag.tag_id());
            self.string(name)?;
            self.value(tag, depth + 1)?;
        }
        self.out.push(TAG_END);
        Ok(())
    }
    fn value(&mut self, value: &TypedNbtValue, depth: usize) -> Result<(), TypedNbtError> {
        check_depth(depth)?;
        use TypedNbtValue as V;
        match value {
            V::Byte(v) => self.out.extend(v.to_be_bytes()),
            V::Short(v) => self.out.extend(v.to_be_bytes()),
            V::Int(v) => self.out.extend(v.to_be_bytes()),
            V::Long(v) => self.out.extend(v.to_be_bytes()),
            V::FloatBits(v) => self.out.extend(v.to_be_bytes()),
            V::DoubleBits(v) => self.out.extend(v.to_be_bytes()),
            V::String(v) => self.string(v)?,
            V::ByteArray(v) => self.byte_array(v)?,
            V::IntArray(v) => self.int_array(v)?,
            V::LongArray(v) => self.long_array(v)?,
            V::List(v) => self.list(v, depth)?,
            V::Compound(v) => self.compound(v, depth)?,
        }
        Ok(())
    }
    fn list(&mut self, list: &TypedNbtList, depth: usize) -> Result<(), TypedNbtError> {
        let (kind, len) = list.kind_len();
        if len != 0 {
            check_depth(depth + 1)?;
        }
        self.out.push(kind);
        self.count(len)?;
        use TypedNbtList as L;
        match list {
            L::Empty => {}
            L::Byte(v) => self.fixed(v, |x| x.to_be_bytes()),
            L::Short(v) => self.fixed(v, |x| x.to_be_bytes()),
            L::Int(v) => self.fixed(v, |x| x.to_be_bytes()),
            L::Long(v) => self.fixed(v, |x| x.to_be_bytes()),
            L::FloatBits(v) => self.fixed(v, |x| x.to_be_bytes()),
            L::DoubleBits(v) => self.fixed(v, |x| x.to_be_bytes()),
            L::ByteArray(v) => {
                for a in v {
                    self.byte_array(a)?;
                }
            }
            L::IntArray(v) => {
                for a in v {
                    self.int_array(a)?;
                }
            }
            L::LongArray(v) => {
                for a in v {
                    self.long_array(a)?;
                }
            }
            L::String(v) => {
                for s in v {
                    self.string(s)?;
                }
            }
            L::List(v) => {
                for inner in v {
                    self.list(inner, depth + 1)?;
                }
            }
            L::Compound(v) => {
                for c in v {
                    self.compound(c, depth + 1)?;
                }
            }
        }
        Ok(())
    }
}
