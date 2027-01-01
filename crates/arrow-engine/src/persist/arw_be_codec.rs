//! Deterministic version-1 binary envelope for complete persisted BE data.
//! NBT uses the exact typed named codec; item components retain their native
//! serde representation as bounded, canonical length-prefixed slot values.
use super::{PersistError, PersistedBlockEntity, PersistedContainer};
use crate::state::world::BlockEntityData;
use arrow_game::{
    item::{ComponentPatchEntry, ItemStack, TextComponent},
    types::BlockEntityGen,
};
use arrow_world::{
    arw::wal::MAX_PAYLOAD,
    nbt::{MAX_NBT_DEPTH, TypedNbtCompound, TypedNbtList, TypedNbtValue},
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{collections::BTreeMap, io::Write};

pub const PAYLOAD_VERSION: u16 = 1;
const MAX_KIND: usize = 256;
fn invalid(reason: &str) -> PersistError {
    PersistError::InvalidRecord(reason.into())
}
type Result<T> = std::result::Result<T, PersistError>;

#[derive(Default)]
struct Bytes(Vec<u8>);
impl Write for Bytes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self
            .0
            .len()
            .checked_add(bytes.len())
            .is_none_or(|n| n > MAX_PAYLOAD)
        {
            return Err(std::io::Error::other("ARW BE payload bound"));
        }
        self.0
            .try_reserve(bytes.len())
            .map_err(|_| std::io::Error::other("ARW BE allocation"))?;
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Bytes {
    fn put(&mut self, bytes: &[u8]) -> Result<()> {
        self.write_all(bytes).map_err(|e| invalid(&e.to_string()))
    }
    fn blob(&mut self, bytes: &[u8]) -> Result<()> {
        let len = u32::try_from(bytes.len()).map_err(|_| invalid("ARW BE payload length"))?;
        self.put(&len.to_le_bytes())?;
        self.put(bytes)
    }
}
struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, tail) = self
            .0
            .split_at_checked(n)
            .ok_or(invalid("truncated ARW BE payload"))?;
        self.0 = tail;
        Ok(head)
    }
    fn fixed<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?
            .try_into()
            .map_err(|_| invalid("ARW BE fixed field"))
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(u8::from_le_bytes(self.fixed()?))
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.fixed()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.fixed()?))
    }
    fn blob(&mut self, max: usize) -> Result<&'a [u8]> {
        let n = u32::from_le_bytes(self.fixed()?) as usize;
        if n > max {
            return Err(invalid("ARW BE blob bound"));
        }
        self.take(n)
    }
}

// The shared NBT encoder bounds node count/depth but not its output byte
// allocation. Admit the exact wire size before materializing a large tree.
struct NbtBound(usize);
impl NbtBound {
    fn add(&mut self, n: usize) -> Result<()> {
        self.0 = self
            .0
            .checked_add(n)
            .filter(|n| *n <= MAX_PAYLOAD)
            .ok_or(invalid("ARW BE NBT byte bound"))?;
        Ok(())
    }
    fn fixed(&mut self, n: usize, width: usize) -> Result<()> {
        self.add(
            n.checked_mul(width)
                .ok_or(invalid("ARW BE NBT array size"))?,
        )
    }
    fn string(&mut self, s: &str) -> Result<()> {
        if s.len() > u16::MAX as usize {
            return Err(invalid("ARW BE NBT string bound"));
        }
        self.add(2 + s.len())
    }
    fn array(&mut self, n: usize, width: usize) -> Result<()> {
        self.add(4)?;
        self.fixed(n, width)
    }
    fn compound(&mut self, c: &TypedNbtCompound, depth: usize) -> Result<()> {
        if depth > MAX_NBT_DEPTH {
            return Err(invalid("ARW BE NBT depth"));
        }
        self.add(1)?;
        for (key, value) in c.iter() {
            self.add(1)?;
            self.string(key)?;
            self.value(value, depth + 1)?;
        }
        Ok(())
    }
    fn value(&mut self, v: &TypedNbtValue, depth: usize) -> Result<()> {
        if depth > MAX_NBT_DEPTH {
            return Err(invalid("ARW BE NBT depth"));
        }
        use TypedNbtValue as V;
        match v {
            V::Byte(_) => self.add(1),
            V::Short(_) => self.add(2),
            V::Int(_) | V::FloatBits(_) => self.add(4),
            V::Long(_) | V::DoubleBits(_) => self.add(8),
            V::String(s) => self.string(s),
            V::ByteArray(v) => self.array(v.len(), 1),
            V::IntArray(v) => self.array(v.len(), 4),
            V::LongArray(v) => self.array(v.len(), 8),
            V::Compound(c) => self.compound(c, depth),
            V::List(l) => self.list(l, depth),
        }
    }
    fn list(&mut self, l: &TypedNbtList, depth: usize) -> Result<()> {
        if depth > MAX_NBT_DEPTH {
            return Err(invalid("ARW BE NBT depth"));
        }
        self.add(5)?;
        use TypedNbtList as L;
        match l {
            L::Empty => Ok(()),
            L::Byte(v) => self.fixed(v.len(), 1),
            L::Short(v) => self.fixed(v.len(), 2),
            L::Int(v) => self.fixed(v.len(), 4),
            L::Long(v) => self.fixed(v.len(), 8),
            L::FloatBits(v) => self.fixed(v.len(), 4),
            L::DoubleBits(v) => self.fixed(v.len(), 8),
            L::ByteArray(v) => {
                for a in v {
                    self.array(a.len(), 1)?;
                }
                Ok(())
            }
            L::IntArray(v) => {
                for a in v {
                    self.array(a.len(), 4)?;
                }
                Ok(())
            }
            L::LongArray(v) => {
                for a in v {
                    self.array(a.len(), 8)?;
                }
                Ok(())
            }
            L::String(v) => {
                for s in v {
                    self.string(s)?;
                }
                Ok(())
            }
            L::List(v) => {
                for inner in v {
                    self.list(inner, depth + 1)?;
                }
                Ok(())
            }
            L::Compound(v) => {
                for c in v {
                    self.compound(c, depth + 1)?;
                }
                Ok(())
            }
        }
    }
}
fn bound_nbt(nbt: &TypedNbtCompound) -> Result<()> {
    NbtBound(3).compound(nbt, 0)
}
fn bound_json_depth(value: &serde_json::Value, depth: usize) -> Result<()> {
    if depth >= 120 {
        return Err(invalid("ARW item JSON nesting bound"));
    }
    match value {
        serde_json::Value::Array(values) => {
            for value in values {
                bound_json_depth(value, depth + 1)?;
            }
        }
        serde_json::Value::Object(values) => {
            for value in values.values() {
                bound_json_depth(value, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}
fn bound_item(item: &ItemStack) -> Result<()> {
    if let ComponentPatchEntry::Add(TextComponent::Json(value)) = &item.components.custom_name {
        bound_json_depth(value, 0)?;
    }
    for value in item.components.unknown_raw.values() {
        bound_json_depth(value, 0)?;
    }
    Ok(())
}

impl PersistedBlockEntity {
    pub fn from_live(data: &BlockEntityData) -> Result<Self> {
        bound_nbt(&data.nbt)?;
        let container = data.container().map(|box_| PersistedContainer {
            capacity: box_.capacity(),
            revision: box_.revision(),
            slots: box_.iter().map(|(i, stack)| (i, stack.clone())).collect(),
        });
        let out = Self {
            kind: data.kind.clone(),
            generation: data.r#gen,
            nbt: data.nbt.clone(),
            container,
            container_rev: data.container_rev(),
        };
        out.validate_shape()?;
        Ok(out)
    }
    fn validate_shape(&self) -> Result<()> {
        if self.kind.is_empty()
            || self.kind.len() > MAX_KIND
            || self.kind.chars().any(char::is_control)
            || self.generation.0 == 0
            || ["id", "x", "y", "z", "Items"]
                .iter()
                .any(|key| self.nbt.get(key).is_some())
        {
            return Err(invalid("invalid ARW BE identity or reserved NBT"));
        }
        if let Some(c) = &self.container {
            if !(1..=54).contains(&c.capacity)
                || c.slots
                    .iter()
                    .any(|(&i, item)| i >= c.capacity || item.count == 0)
            {
                return Err(invalid("invalid ARW container slots"));
            }
        } else if self.container_rev != 0 {
            return Err(invalid("noncontainer revision"));
        }
        Ok(())
    }
    pub fn encode_payload(&self) -> Result<Vec<u8>> {
        self.validate_shape()?;
        let mut out = Bytes::default();
        out.blob(self.kind.as_bytes())?;
        out.put(&self.generation.0.to_le_bytes())?;
        out.put(&self.container_rev.to_le_bytes())?;
        bound_nbt(&self.nbt)?;
        let nbt = self
            .nbt
            .encode_named("")
            .map_err(|e| invalid(&e.to_string()))?;
        out.blob(&nbt)?;
        if let Some(c) = &self.container {
            out.put(&[1])?;
            out.put(&(c.capacity as u16).to_le_bytes())?;
            out.put(&c.revision.to_le_bytes())?;
            out.put(&(c.slots.len() as u16).to_le_bytes())?;
            for (&i, item) in &c.slots {
                bound_item(item)?;
                out.put(&(i as u16).to_le_bytes())?;
                let mut encoded = Bytes::default();
                serde_json::to_writer(&mut encoded, item).map_err(|e| invalid(&e.to_string()))?;
                out.blob(&encoded.0)?;
            }
        } else {
            out.put(&[0])?;
        }
        Ok(out.0)
    }
    pub fn decode_payload(payload_version: u16, bytes: &[u8]) -> Result<Self> {
        if payload_version != PAYLOAD_VERSION || bytes.len() > MAX_PAYLOAD {
            return Err(invalid("ARW BE payload version or size"));
        }
        let mut r = Reader(bytes);
        let kind = std::str::from_utf8(r.blob(MAX_KIND)?)
            .map_err(|_| invalid("ARW BE kind UTF-8"))?
            .to_owned();
        let generation = BlockEntityGen(r.u64()?);
        let container_rev = r.u64()?;
        let (name, nbt) = TypedNbtCompound::decode_named(r.blob(MAX_PAYLOAD)?)
            .map_err(|e| invalid(&e.to_string()))?;
        if !name.is_empty() {
            return Err(invalid("ARW BE root name"));
        }
        let container = match r.u8()? {
            0 => None,
            1 => {
                let capacity = usize::from(r.u16()?);
                let revision = r.u64()?;
                let count = usize::from(r.u16()?);
                if !(1..=54).contains(&capacity) || count > capacity {
                    return Err(invalid("ARW BE slot count/capacity"));
                }
                let mut slots = BTreeMap::new();
                let mut last = None;
                for _ in 0..count {
                    let index = usize::from(r.u16()?);
                    if index >= capacity || last.is_some_and(|prior| prior >= index) {
                        return Err(invalid("ARW BE slot order"));
                    }
                    last = Some(index);
                    let item: ItemStack = serde_json::from_slice(r.blob(MAX_PAYLOAD)?)
                        .map_err(|e| invalid(&e.to_string()))?;
                    if item.count == 0 {
                        return Err(invalid("ARW BE zero slot count"));
                    }
                    slots.insert(index, item);
                }
                Some(PersistedContainer {
                    capacity,
                    revision,
                    slots,
                })
            }
            _ => return Err(invalid("ARW BE container presence")),
        };
        if !r.0.is_empty() {
            return Err(invalid("ARW BE trailing bytes"));
        }
        let out = Self {
            kind,
            generation,
            nbt,
            container,
            container_rev,
        };
        // Exact canonical bytes reject ignored fields, duplicate map keys,
        // reordered item JSON, noncanonical NBT and every lossy conversion.
        if out.encode_payload()?.as_slice() != bytes {
            return Err(invalid("noncanonical ARW BE payload"));
        }
        Ok(out)
    }
}
impl Serialize for PersistedBlockEntity {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let bytes = self.encode_payload().map_err(serde::ser::Error::custom)?;
        (PAYLOAD_VERSION, hex::encode(bytes)).serialize(s)
    }
}
impl<'de> Deserialize<'de> for PersistedBlockEntity {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let (version, encoded) = <(u16, String)>::deserialize(d)?;
        if encoded.len() > MAX_PAYLOAD * 2 {
            return Err(serde::de::Error::custom("ARW BE hex bound"));
        }
        let bytes = hex::decode(&encoded).map_err(serde::de::Error::custom)?;
        if hex::encode(&bytes) != encoded {
            return Err(serde::de::Error::custom("noncanonical ARW BE hex"));
        }
        Self::decode_payload(version, &bytes).map_err(serde::de::Error::custom)
    }
}
