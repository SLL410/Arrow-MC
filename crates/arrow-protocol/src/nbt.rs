//! Clean-room **Network NBT** (nameless root tag) and **Named-Root NBT**
//! encoder/decoder for RegistryData, Text components, Display/Item data,
//! and Anvil world loading.

use bytes::{BufMut, BytesMut};
use serde_json::Value;

use crate::types::{PacketReader, ProtocolError, ProtocolResult};

/// Maximum allowed nesting depth when decoding untrusted NBT payloads.
pub const MAX_NBT_DEPTH: usize = 512;

/// Maximum allowed array/list element count during NBT decoding.
pub const MAX_NBT_ELEMENTS: usize = 4_194_304;

pub const TAG_END: u8 = 0;
pub const TAG_BYTE: u8 = 1;
pub const TAG_SHORT: u8 = 2;
pub const TAG_INT: u8 = 3;
pub const TAG_LONG: u8 = 4;
pub const TAG_FLOAT: u8 = 5;
pub const TAG_DOUBLE: u8 = 6;
pub const TAG_BYTE_ARRAY: u8 = 7;
pub const TAG_STRING: u8 = 8;
pub const TAG_LIST: u8 = 9;
pub const TAG_COMPOUND: u8 = 10;
pub const TAG_INT_ARRAY: u8 = 11;
pub const TAG_LONG_ARRAY: u8 = 12;

/// An NBT tag value.
#[derive(Debug, Clone, PartialEq)]
pub enum NbtTag {
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    ByteArray(Vec<i8>),
    String(String),
    List(Vec<NbtTag>),
    Compound(NbtCompound),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
}

/// Insertion-ordered NBT Compound tag.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NbtCompound {
    entries: Vec<(String, NbtTag)>,
}

impl NbtCompound {
    #[inline]
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    #[inline]
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            entries: Vec::with_capacity(cap),
        }
    }

    /// Inserts or replaces an entry, preserving key order.
    pub fn insert(&mut self, key: impl Into<String>, value: NbtTag) {
        let key = key.into();
        if let Some((_, existing)) = self.entries.iter_mut().find(|(k, _)| k == &key) {
            *existing = value;
        } else {
            self.entries.push((key, value));
        }
    }

    /// Appends an entry directly without O(N) duplicate-key scanning (used by binary NBT decoders).
    #[inline]
    pub fn push_unchecked(&mut self, key: String, value: NbtTag) {
        self.entries.push((key, value));
    }

    /// Builder-style insertion.
    #[inline]
    pub fn with(mut self, key: impl Into<String>, value: NbtTag) -> Self {
        self.insert(key, value);
        self
    }

    #[inline]
    pub fn get(&self, key: &str) -> Option<&NbtTag> {
        self.entries
            .iter()
            .find_map(|(k, v)| (k == key).then_some(v))
    }

    #[inline]
    pub fn get_str(&self, key: &str) -> Option<&str> {
        match self.get(key) {
            Some(NbtTag::String(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    #[inline]
    pub fn get_int(&self, key: &str) -> Option<i32> {
        match self.get(key) {
            Some(NbtTag::Int(v)) => Some(*v),
            _ => None,
        }
    }

    #[inline]
    pub fn get_long(&self, key: &str) -> Option<i64> {
        match self.get(key) {
            Some(NbtTag::Long(v)) => Some(*v),
            _ => None,
        }
    }

    #[inline]
    pub fn get_byte(&self, key: &str) -> Option<i8> {
        match self.get(key) {
            Some(NbtTag::Byte(v)) => Some(*v),
            _ => None,
        }
    }

    #[inline]
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get_byte(key).map(|b| b != 0)
    }

    #[inline]
    pub fn get_compound(&self, key: &str) -> Option<&NbtCompound> {
        match self.get(key) {
            Some(NbtTag::Compound(c)) => Some(c),
            _ => None,
        }
    }

    #[inline]
    pub fn entries(&self) -> &[(String, NbtTag)] {
        &self.entries
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl NbtTag {
    /// Returns the numeric NBT tag type ID (`1..=12`).
    #[inline]
    pub const fn tag_id(&self) -> u8 {
        match self {
            Self::Byte(_) => TAG_BYTE,
            Self::Short(_) => TAG_SHORT,
            Self::Int(_) => TAG_INT,
            Self::Long(_) => TAG_LONG,
            Self::Float(_) => TAG_FLOAT,
            Self::Double(_) => TAG_DOUBLE,
            Self::ByteArray(_) => TAG_BYTE_ARRAY,
            Self::String(_) => TAG_STRING,
            Self::List(_) => TAG_LIST,
            Self::Compound(_) => TAG_COMPOUND,
            Self::IntArray(_) => TAG_INT_ARRAY,
            Self::LongArray(_) => TAG_LONG_ARRAY,
        }
    }

    /// Convenience constructor for a boolean NBT Byte (`0` or `1`).
    #[inline]
    pub const fn bool(value: bool) -> Self {
        Self::Byte(if value { 1 } else { 0 })
    }

    /// Convenience constructor for a plain text component compound `{ "text": ... }`.
    #[inline]
    pub fn text_literal(text: impl Into<String>) -> Self {
        Self::Compound(NbtCompound::new().with("text", Self::String(text.into())))
    }

    /// Converts a JSON value (such as a Text Component or RegistryData entry) into an `NbtTag`.
    pub fn from_json(value: &Value) -> ProtocolResult<Self> {
        match value {
            Value::Null => Ok(Self::Compound(NbtCompound::new())),
            Value::Bool(b) => Ok(Self::bool(*b)),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    if let Ok(i32_val) = i32::try_from(i) {
                        Ok(Self::Int(i32_val))
                    } else {
                        Ok(Self::Long(i))
                    }
                } else if let Some(u) = n.as_u64() {
                    if let Ok(i32_val) = i32::try_from(u) {
                        Ok(Self::Int(i32_val))
                    } else if let Ok(i64_val) = i64::try_from(u) {
                        Ok(Self::Long(i64_val))
                    } else {
                        Ok(Self::Double(u as f64))
                    }
                } else if let Some(f) = n.as_f64() {
                    Ok(Self::Double(f))
                } else {
                    Err(ProtocolError::Nbt("unsupported JSON number".into()))
                }
            }
            Value::String(s) => Ok(Self::String(s.clone())),
            Value::Array(arr) => {
                let mut items = Vec::with_capacity(arr.len());
                for elem in arr {
                    items.push(Self::from_json(elem)?);
                }
                // NBT lists must be homogeneous; wrap heterogeneous JSON arrays as `{ "": elem }`.
                if let Some(first_id) = items.first().map(Self::tag_id)
                    && items.iter().any(|t| t.tag_id() != first_id)
                {
                    let wrapped = items
                        .into_iter()
                        .map(|t| match t {
                            Self::Compound(c) => Self::Compound(c),
                            other => Self::Compound(NbtCompound::new().with("", other)),
                        })
                        .collect();
                    return Ok(Self::List(wrapped));
                }
                Ok(Self::List(items))
            }
            Value::Object(map) => {
                let mut compound = NbtCompound::with_capacity(map.len());
                for (k, v) in map {
                    compound.insert(k.clone(), Self::from_json(v)?);
                }
                Ok(Self::Compound(compound))
            }
        }
    }

    /// Encodes this tag as **Network NBT** (nameless root tag: `[tag_id][payload]`).
    ///
    /// Used in `registry_data`, Text components, `system_chat`, `set_entity_data`, etc.
    pub fn encode_network(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        buf.put_u8(self.tag_id());
        encode_payload(self, buf, 0)
    }

    /// Decodes a **Network NBT** (nameless root tag) value.
    pub fn decode_network(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let tag_id = reader.read_u8()?;
        if tag_id == TAG_END {
            return Err(ProtocolError::Nbt(
                "unexpected TAG_END as network NBT root".into(),
            ));
        }
        decode_payload(tag_id, reader, 0)
    }

    /// Encodes an optional **Network NBT** tag (`None => 0x00 TAG_END`, `Some(t) => t.encode_network`).
    pub fn encode_optional_network(tag: Option<&Self>, buf: &mut BytesMut) -> ProtocolResult<()> {
        match tag {
            Some(t) => t.encode_network(buf),
            None => {
                buf.put_u8(TAG_END);
                Ok(())
            }
        }
    }

    /// Decodes an optional **Network NBT** tag (`0x00 TAG_END => Ok(None)`).
    pub fn decode_optional_network(reader: &mut PacketReader<'_>) -> ProtocolResult<Option<Self>> {
        let tag_id = reader.read_u8()?;
        if tag_id == TAG_END {
            return Ok(None);
        }
        Ok(Some(decode_payload(tag_id, reader, 0)?))
    }

    /// Encodes this tag as **Standard Named-Root NBT** (`[tag_id][u16 name_len][name][payload]`).
    ///
    /// Used for Anvil region chunks and `.dat` files on disk.
    pub fn encode_named(&self, root_name: &str, buf: &mut BytesMut) -> ProtocolResult<()> {
        buf.put_u8(self.tag_id());
        write_nbt_string(root_name, buf)?;
        encode_payload(self, buf, 0)
    }

    /// Decodes a **Standard Named-Root NBT** value, returning `(root_name, tag)`.
    pub fn decode_named(reader: &mut PacketReader<'_>) -> ProtocolResult<(String, Self)> {
        let tag_id = reader.read_u8()?;
        if tag_id == TAG_END {
            return Err(ProtocolError::Nbt(
                "unexpected TAG_END as named NBT root".into(),
            ));
        }
        let name = read_nbt_string(reader)?;
        let tag = decode_payload(tag_id, reader, 0)?;
        Ok((name, tag))
    }
}

/// Encodes a compound as **Network NBT** (nameless root: `0x0A` immediately followed by entries + `0x00`).
pub fn encode_network_compound(compound: &NbtCompound, buf: &mut BytesMut) -> ProtocolResult<()> {
    buf.put_u8(TAG_COMPOUND);
    encode_compound_body(compound, buf, 0)
}

/// Decodes a **Network NBT** nameless root compound.
pub fn decode_network_compound(reader: &mut PacketReader<'_>) -> ProtocolResult<NbtCompound> {
    let tag_id = reader.read_u8()?;
    if tag_id != TAG_COMPOUND {
        return Err(ProtocolError::Nbt(format!(
            "expected network NBT root compound (10), got tag {tag_id}"
        )));
    }
    decode_compound_body(reader, 0)
}

/// Encodes a compound as **Standard Named-Root NBT** (`0x0A` + name + entries + `0x00`).
pub fn encode_named_compound(
    root_name: &str,
    compound: &NbtCompound,
    buf: &mut BytesMut,
) -> ProtocolResult<()> {
    buf.put_u8(TAG_COMPOUND);
    write_nbt_string(root_name, buf)?;
    encode_compound_body(compound, buf, 0)
}

/// Decodes a **Standard Named-Root NBT** compound, returning `(root_name, compound)`.
pub fn decode_named_compound(
    reader: &mut PacketReader<'_>,
) -> ProtocolResult<(String, NbtCompound)> {
    let tag_id = reader.read_u8()?;
    if tag_id != TAG_COMPOUND {
        return Err(ProtocolError::Nbt(format!(
            "expected named NBT root compound (10), got tag {tag_id}"
        )));
    }
    let name = read_nbt_string(reader)?;
    let compound = decode_compound_body(reader, 0)?;
    Ok((name, compound))
}

fn write_nbt_string(s: &str, buf: &mut BytesMut) -> ProtocolResult<()> {
    let len = u16::try_from(s.len()).map_err(|_| {
        ProtocolError::Nbt(format!("NBT string length {} exceeds u16::MAX", s.len()))
    })?;
    buf.put_u16(len);
    buf.extend_from_slice(s.as_bytes());
    Ok(())
}

fn read_nbt_string(reader: &mut PacketReader<'_>) -> ProtocolResult<String> {
    let len = usize::from(reader.read_u16()?);
    let bytes = reader.read_bytes(len)?;
    let s = std::str::from_utf8(bytes)?;
    Ok(s.to_owned())
}

fn encode_payload(tag: &NbtTag, buf: &mut BytesMut, depth: usize) -> ProtocolResult<()> {
    if depth > MAX_NBT_DEPTH {
        return Err(ProtocolError::Nbt("NBT nesting depth exceeded".into()));
    }
    match tag {
        NbtTag::Byte(v) => buf.put_i8(*v),
        NbtTag::Short(v) => buf.put_i16(*v),
        NbtTag::Int(v) => buf.put_i32(*v),
        NbtTag::Long(v) => buf.put_i64(*v),
        NbtTag::Float(v) => buf.put_f32(*v),
        NbtTag::Double(v) => buf.put_f64(*v),
        NbtTag::ByteArray(arr) => {
            let len = i32::try_from(arr.len())
                .map_err(|_| ProtocolError::Nbt("ByteArray exceeds i32::MAX".into()))?;
            buf.put_i32(len);
            for &b in arr {
                buf.put_i8(b);
            }
        }
        NbtTag::String(s) => write_nbt_string(s, buf)?,
        NbtTag::List(items) => {
            if items.is_empty() {
                buf.put_u8(TAG_END);
                buf.put_i32(0);
            } else {
                let elem_id = items[0].tag_id();
                if items.iter().any(|it| it.tag_id() != elem_id) {
                    return Err(ProtocolError::Nbt(
                        "NBT List contains heterogeneous element types".into(),
                    ));
                }
                let len = i32::try_from(items.len())
                    .map_err(|_| ProtocolError::Nbt("List exceeds i32::MAX".into()))?;
                buf.put_u8(elem_id);
                buf.put_i32(len);
                for item in items {
                    encode_payload(item, buf, depth + 1)?;
                }
            }
        }
        NbtTag::Compound(compound) => encode_compound_body(compound, buf, depth + 1)?,
        NbtTag::IntArray(arr) => {
            let len = i32::try_from(arr.len())
                .map_err(|_| ProtocolError::Nbt("IntArray exceeds i32::MAX".into()))?;
            buf.put_i32(len);
            for &v in arr {
                buf.put_i32(v);
            }
        }
        NbtTag::LongArray(arr) => {
            let len = i32::try_from(arr.len())
                .map_err(|_| ProtocolError::Nbt("LongArray exceeds i32::MAX".into()))?;
            buf.put_i32(len);
            for &v in arr {
                buf.put_i64(v);
            }
        }
    }
    Ok(())
}

fn encode_compound_body(
    compound: &NbtCompound,
    buf: &mut BytesMut,
    depth: usize,
) -> ProtocolResult<()> {
    if depth > MAX_NBT_DEPTH {
        return Err(ProtocolError::Nbt("NBT nesting depth exceeded".into()));
    }
    for (name, val) in compound.entries() {
        buf.put_u8(val.tag_id());
        write_nbt_string(name, buf)?;
        encode_payload(val, buf, depth + 1)?;
    }
    buf.put_u8(TAG_END);
    Ok(())
}

fn decode_payload(
    tag_id: u8,
    reader: &mut PacketReader<'_>,
    depth: usize,
) -> ProtocolResult<NbtTag> {
    if depth > MAX_NBT_DEPTH {
        return Err(ProtocolError::Nbt("NBT nesting depth exceeded".into()));
    }
    match tag_id {
        TAG_BYTE => Ok(NbtTag::Byte(reader.read_i8()?)),
        TAG_SHORT => Ok(NbtTag::Short(reader.read_i16()?)),
        TAG_INT => Ok(NbtTag::Int(reader.read_i32()?)),
        TAG_LONG => Ok(NbtTag::Long(reader.read_i64()?)),
        TAG_FLOAT => Ok(NbtTag::Float(reader.read_f32()?)),
        TAG_DOUBLE => Ok(NbtTag::Double(reader.read_f64()?)),
        TAG_BYTE_ARRAY => {
            let len = read_checked_nbt_len(reader)?;
            let raw = reader.read_bytes(len)?;
            Ok(NbtTag::ByteArray(raw.iter().map(|&b| b as i8).collect()))
        }
        TAG_STRING => Ok(NbtTag::String(read_nbt_string(reader)?)),
        TAG_LIST => {
            let elem_id = reader.read_u8()?;
            let raw_len = reader.read_i32()?;
            if raw_len <= 0 {
                return Ok(NbtTag::List(Vec::new()));
            }
            let len = raw_len as usize;
            if len > MAX_NBT_ELEMENTS {
                return Err(ProtocolError::LengthExceedsLimit {
                    len,
                    max: MAX_NBT_ELEMENTS,
                });
            }
            if elem_id == TAG_END {
                return Err(ProtocolError::Nbt(
                    "non-empty NBT List has TAG_END element type".into(),
                ));
            }
            let mut items = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                items.push(decode_payload(elem_id, reader, depth + 1)?);
            }
            Ok(NbtTag::List(items))
        }
        TAG_COMPOUND => Ok(NbtTag::Compound(decode_compound_body(reader, depth + 1)?)),
        TAG_INT_ARRAY => {
            let len = read_checked_nbt_len(reader)?;
            let mut arr = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                arr.push(reader.read_i32()?);
            }
            Ok(NbtTag::IntArray(arr))
        }
        TAG_LONG_ARRAY => {
            let len = read_checked_nbt_len(reader)?;
            let mut arr = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                arr.push(reader.read_i64()?);
            }
            Ok(NbtTag::LongArray(arr))
        }
        other => Err(ProtocolError::Nbt(format!("unknown NBT tag id {other}"))),
    }
}

fn decode_compound_body(
    reader: &mut PacketReader<'_>,
    depth: usize,
) -> ProtocolResult<NbtCompound> {
    if depth > MAX_NBT_DEPTH {
        return Err(ProtocolError::Nbt("NBT nesting depth exceeded".into()));
    }
    let mut compound = NbtCompound::new();
    loop {
        let tag_id = reader.read_u8()?;
        if tag_id == TAG_END {
            break;
        }
        let name = read_nbt_string(reader)?;
        let value = decode_payload(tag_id, reader, depth + 1)?;
        compound.push_unchecked(name, value);
    }
    Ok(compound)
}

fn read_checked_nbt_len(reader: &mut PacketReader<'_>) -> ProtocolResult<usize> {
    let raw = reader.read_i32()?;
    if raw < 0 {
        return Err(ProtocolError::NegativeLength(raw));
    }
    let len = raw as usize;
    if len > MAX_NBT_ELEMENTS {
        return Err(ProtocolError::LengthExceedsLimit {
            len,
            max: MAX_NBT_ELEMENTS,
        });
    }
    Ok(len)
}
