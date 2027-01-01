//! Deterministic versioned binary envelope for complete persisted BE data.
//! NBT uses the existing exact typed named codec. V1 slot blobs are canonical
//! JSON; V2 writes native typed item patches and opaque value trees in binary.
use super::{PersistError, PersistedBlockEntity, PersistedContainer};
use crate::state::world::BlockEntityData;
use arrow_game::{
    item::{ComponentPatchEntry, EnchantmentLevels, ItemComponents, ItemStack, TextComponent},
    types::{BlockEntityGen, EnchantId, ItemId},
};
use arrow_world::{
    arw::wal::MAX_PAYLOAD,
    nbt::{MAX_NBT_DEPTH, TypedNbtCompound, TypedNbtList, TypedNbtValue},
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Number, Value};
use std::{collections::BTreeMap, io::Write};

pub const PAYLOAD_VERSION: u16 = 2;
pub(super) const LEGACY_PAYLOAD_VERSION: u16 = 1;
const MAX_KIND: usize = 256;
const MAX_ITEM_DEPTH: usize = 120;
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
    if depth >= MAX_ITEM_DEPTH {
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

fn write_var(out: &mut Bytes, mut value: u64) -> Result<()> {
    while value >= 128 {
        out.put(&[(value as u8 & 0x7f) | 0x80])?;
        value >>= 7;
    }
    out.put(&[value as u8])
}

fn read_var(r: &mut Reader<'_>) -> Result<u64> {
    let mut value = 0;
    for shift in (0..=63).step_by(7) {
        let byte = r.u8()?;
        if shift == 63 && byte > 1 {
            return Err(invalid("ARW item integer overflow"));
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            if shift != 0 && byte == 0 {
                return Err(invalid("noncanonical ARW item integer"));
            }
            return Ok(value);
        }
    }
    Err(invalid("ARW item integer overflow"))
}

fn write_count(out: &mut Bytes, count: usize) -> Result<()> {
    write_var(
        out,
        u64::try_from(count).map_err(|_| invalid("ARW item count"))?,
    )
}

fn read_count(r: &mut Reader<'_>, min_bytes: usize) -> Result<usize> {
    let count = usize::try_from(read_var(r)?).map_err(|_| invalid("ARW item count"))?;
    if count > r.0.len() / min_bytes {
        return Err(invalid("ARW item count bound"));
    }
    Ok(count)
}

fn write_str(out: &mut Bytes, value: &str) -> Result<()> {
    write_count(out, value.len())?;
    out.put(value.as_bytes())
}

fn read_str<'a>(r: &mut Reader<'a>) -> Result<&'a str> {
    let len = read_count(r, 1)?;
    std::str::from_utf8(r.take(len)?).map_err(|_| invalid("ARW item string UTF-8"))
}

// Value kinds: null, false, true, unsigned, negative magnitude, float,
// string, array, object. The native opaque component tree stays lossless;
// there is no textual JSON, protocol projection or inferred item schema.
fn write_value(out: &mut Bytes, value: &Value, depth: usize) -> Result<()> {
    if depth >= MAX_ITEM_DEPTH {
        return Err(invalid("ARW item value nesting bound"));
    }
    match value {
        Value::Null => out.put(&[0]),
        Value::Bool(false) => out.put(&[1]),
        Value::Bool(true) => out.put(&[2]),
        Value::Number(number) => {
            if let Some(n) = number.as_u64() {
                out.put(&[3])?;
                write_var(out, n)
            } else if let Some(n) = number.as_i64() {
                out.put(&[4])?;
                write_var(out, n.unsigned_abs())
            } else {
                let n = number.as_f64().ok_or(invalid("ARW item number"))?;
                if !n.is_finite() {
                    return Err(invalid("ARW item nonfinite number"));
                }
                // R565: preserve exact float bits, including signed zero,
                // because the v1 canonical input digest remains authoritative.
                out.put(&[5])?;
                out.put(&n.to_bits().to_le_bytes())
            }
        }
        Value::String(value) => {
            out.put(&[6])?;
            write_str(out, value)
        }
        Value::Array(values) => {
            out.put(&[7])?;
            write_count(out, values.len())?;
            for value in values {
                write_value(out, value, depth + 1)?;
            }
            Ok(())
        }
        Value::Object(values) => {
            out.put(&[8])?;
            write_entries(out, values.len(), values.iter(), depth + 1)
        }
    }
}

fn write_entries<'a>(
    out: &mut Bytes,
    count: usize,
    entries: impl Iterator<Item = (&'a String, &'a Value)>,
    depth: usize,
) -> Result<()> {
    write_count(out, count)?;
    for (key, value) in entries {
        write_str(out, key)?;
        write_value(out, value, depth)?;
    }
    Ok(())
}

fn read_entries(
    r: &mut Reader<'_>,
    depth: usize,
    mut insert: impl FnMut(String, Value),
) -> Result<()> {
    let count = read_count(r, 2)?;
    let mut last = None;
    for _ in 0..count {
        let key = read_str(r)?;
        if last.is_some_and(|prior: &str| prior >= key) {
            return Err(invalid("ARW item map key order"));
        }
        last = Some(key);
        insert(key.to_owned(), read_value(r, depth)?);
    }
    Ok(())
}

fn read_value(r: &mut Reader<'_>, depth: usize) -> Result<Value> {
    if depth >= MAX_ITEM_DEPTH {
        return Err(invalid("ARW item value nesting bound"));
    }
    Ok(match r.u8()? {
        0 => Value::Null,
        1 => Value::Bool(false),
        2 => Value::Bool(true),
        3 => Value::Number(Number::from(read_var(r)?)),
        4 => {
            let magnitude = read_var(r)?;
            let n = if magnitude == (1u64 << 63) {
                i64::MIN
            } else {
                let n = i64::try_from(magnitude).map_err(|_| invalid("ARW item signed number"))?;
                if n == 0 {
                    return Err(invalid("noncanonical ARW item negative zero"));
                }
                -n
            };
            Value::Number(Number::from(n))
        }
        5 => Value::Number(
            Number::from_f64(f64::from_bits(r.u64()?))
                .ok_or(invalid("ARW item nonfinite number"))?,
        ),
        6 => Value::String(read_str(r)?.to_owned()),
        7 => {
            let count = read_count(r, 1)?;
            let mut values = Vec::new();
            for _ in 0..count {
                values
                    .try_reserve(1)
                    .map_err(|_| invalid("ARW item array allocation"))?;
                values.push(read_value(r, depth + 1)?);
            }
            Value::Array(values)
        }
        8 => {
            let mut map = serde_json::Map::new();
            read_entries(r, depth + 1, |key, value| {
                map.insert(key, value);
            })?;
            Value::Object(map)
        }
        _ => return Err(invalid("ARW item value kind")),
    })
}

// Patch tags follow the native three-way algebra; no prototype lookup.
fn write_patch<T>(
    out: &mut Bytes,
    patch: &ComponentPatchEntry<T>,
    add: impl FnOnce(&mut Bytes, &T) -> Result<()>,
) -> Result<()> {
    match patch {
        ComponentPatchEntry::Inherit => out.put(&[0]),
        ComponentPatchEntry::Remove => out.put(&[1]),
        ComponentPatchEntry::Add(value) => {
            out.put(&[2])?;
            add(out, value)
        }
    }
}

fn read_patch<'a, T>(
    r: &mut Reader<'a>,
    add: impl FnOnce(&mut Reader<'a>) -> Result<T>,
) -> Result<ComponentPatchEntry<T>> {
    Ok(match r.u8()? {
        0 => ComponentPatchEntry::Inherit,
        1 => ComponentPatchEntry::Remove,
        2 => ComponentPatchEntry::Add(add(r)?),
        _ => return Err(invalid("ARW item patch kind")),
    })
}

fn write_binary_item(out: &mut Bytes, item: &ItemStack) -> Result<()> {
    write_var(out, u64::from(item.item.0))?;
    write_var(out, u64::from(item.count))?;
    let c = &item.components;
    let number = |out: &mut Bytes, value: &u32| write_var(out, u64::from(*value));
    write_patch(out, &c.damage, number)?;
    write_patch(out, &c.max_damage, number)?;
    write_patch(out, &c.unbreakable, |out, value| {
        out.put(&[u8::from(*value)])
    })?;
    write_patch(out, &c.custom_name, |out, value| match value {
        TextComponent::Plain(value) => {
            out.put(&[0])?;
            write_str(out, value)
        }
        TextComponent::Json(value) => {
            out.put(&[1])?;
            write_value(out, value, 0)
        }
    })?;
    write_patch(out, &c.enchantments, |out, value| {
        write_count(out, value.0.len())?;
        for (id, level) in &value.0 {
            write_var(out, u64::from(id.0))?;
            write_var(out, u64::from(*level))?;
        }
        Ok(())
    })?;
    write_entries(out, c.unknown_raw.len(), c.unknown_raw.iter(), 0)
}

fn read_binary_item(bytes: &[u8]) -> Result<ItemStack> {
    let mut r = Reader(bytes);
    let item = ItemId(u32::try_from(read_var(&mut r)?).map_err(|_| invalid("ARW item ID"))?);
    let count = u16::try_from(read_var(&mut r)?).map_err(|_| invalid("ARW item stack count"))?;
    let number = |r: &mut Reader<'_>| {
        u32::try_from(read_var(r)?).map_err(|_| invalid("ARW item patch number"))
    };
    let damage = read_patch(&mut r, number)?;
    let max_damage = read_patch(&mut r, number)?;
    let unbreakable = read_patch(&mut r, |r| match r.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(invalid("ARW item boolean")),
    })?;
    let custom_name = read_patch(&mut r, |r| match r.u8()? {
        0 => Ok(TextComponent::Plain(read_str(r)?.to_owned())),
        1 => Ok(TextComponent::Json(read_value(r, 0)?)),
        _ => Err(invalid("ARW item text kind")),
    })?;
    let enchantments = read_patch(&mut r, |r| {
        let count = read_count(r, 2)?;
        if count > usize::from(u16::MAX) + 1 {
            return Err(invalid("ARW item enchantment count"));
        }
        let mut levels = BTreeMap::new();
        let mut last = None;
        for _ in 0..count {
            let id = EnchantId(
                u16::try_from(read_var(r)?).map_err(|_| invalid("ARW item enchantment ID"))?,
            );
            if last.is_some_and(|prior| prior >= id) {
                return Err(invalid("ARW item enchantment order"));
            }
            last = Some(id);
            let level =
                u16::try_from(read_var(r)?).map_err(|_| invalid("ARW item enchantment level"))?;
            levels.insert(id, level);
        }
        Ok(EnchantmentLevels(levels))
    })?;
    let mut unknown_raw = BTreeMap::new();
    read_entries(&mut r, 0, |key, value| {
        unknown_raw.insert(key, value);
    })?;
    if !r.0.is_empty() {
        return Err(invalid("ARW item trailing bytes"));
    }
    Ok(ItemStack {
        item,
        count,
        components: ItemComponents {
            damage,
            max_damage,
            unbreakable,
            custom_name,
            enchantments,
            unknown_raw,
        },
    })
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
        self.encode_payload_version(PAYLOAD_VERSION)
    }

    // Legacy canonical bytes are retained for exact v1 validation and
    // versioned input identity, never selected by the current disk writer.
    pub(super) fn encode_payload_version(&self, version: u16) -> Result<Vec<u8>> {
        if !matches!(version, LEGACY_PAYLOAD_VERSION | PAYLOAD_VERSION) {
            return Err(invalid("ARW BE payload version"));
        }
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
                match version {
                    LEGACY_PAYLOAD_VERSION => serde_json::to_writer(&mut encoded, item)
                        .map_err(|e| invalid(&e.to_string()))?,
                    PAYLOAD_VERSION => write_binary_item(&mut encoded, item)?,
                    _ => return Err(invalid("ARW BE payload version")),
                }
                out.blob(&encoded.0)?;
            }
        } else {
            out.put(&[0])?;
        }
        Ok(out.0)
    }
    pub fn decode_payload(payload_version: u16, bytes: &[u8]) -> Result<Self> {
        if !matches!(payload_version, LEGACY_PAYLOAD_VERSION | PAYLOAD_VERSION)
            || bytes.len() > MAX_PAYLOAD
        {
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
                    let blob = r.blob(MAX_PAYLOAD)?;
                    let item: ItemStack = match payload_version {
                        LEGACY_PAYLOAD_VERSION => {
                            serde_json::from_slice(blob).map_err(|e| invalid(&e.to_string()))?
                        }
                        PAYLOAD_VERSION => read_binary_item(blob)?,
                        _ => return Err(invalid("ARW BE payload version")),
                    };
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
        // Validate against the original format: never re-encode a v1 image
        // as v2 for its canonicality proof. Both reject lossy conversions.
        if out.encode_payload_version(payload_version)?.as_slice() != bytes {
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
