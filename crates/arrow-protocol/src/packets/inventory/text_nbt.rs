use super::*;
use crate::types::{
    DEFAULT_MAX_STRING_CHARS, Identifier, PacketReader, ProtocolError, ProtocolResult, write_varint,
};
use bytes::{BufMut, BytesMut};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

// ComponentSerialization is DFU NBT, not a UTF-8 JSON string or a binary
// discriminator. This tag tree is only a transport intermediate for typed
// decoders. Arbitrary NBT is exposed only where an actual schema contains a
// tag (custom click payload / NbtPredicate), not for Component itself.
#[derive(Debug, Clone, PartialEq)]
pub enum DfuNbt {
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    ByteArray(Vec<i8>),
    String(JavaString),
    List(Vec<DfuNbt>),
    Compound(BTreeMap<JavaString, DfuNbt>),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
}
pub(super) type DfuFields = BTreeMap<JavaString, DfuNbt>;
pub(super) const MAX_RICH_DEPTH: usize = 32;
pub(super) const MAX_RICH_NODES: usize = 65536;
pub(super) fn rich_err(s: impl Into<String>) -> ProtocolError {
    ProtocolError::Nbt(s.into())
}
pub(super) fn rich_depth(n: usize) -> ProtocolResult<()> {
    if n > MAX_RICH_DEPTH {
        Err(rich_err("rich component depth limit"))
    } else {
        Ok(())
    }
}
impl DfuNbt {
    fn kind(&self) -> u8 {
        match self {
            Self::Byte(_) => 1,
            Self::Short(_) => 2,
            Self::Int(_) => 3,
            Self::Long(_) => 4,
            Self::Float(_) => 5,
            Self::Double(_) => 6,
            Self::ByteArray(_) => 7,
            Self::String(_) => 8,
            Self::List(_) => 9,
            Self::Compound(_) => 10,
            Self::IntArray(_) => 11,
            Self::LongArray(_) => 12,
        }
    }
    fn write_value(
        &self,
        out: &mut BytesMut,
        depth: usize,
        budget: &mut usize,
    ) -> ProtocolResult<()> {
        out.put_u8(self.kind());
        self.write_body(out, depth, budget)
    }
    fn write_body(
        &self,
        out: &mut BytesMut,
        depth: usize,
        budget: &mut usize,
    ) -> ProtocolResult<()> {
        rich_depth(depth)?;
        *budget = budget
            .checked_sub(1)
            .ok_or_else(|| rich_err("DFU node limit"))?;
        match self {
            Self::Byte(v) => out.put_i8(*v),
            Self::Short(v) => out.put_i16(*v),
            Self::Int(v) => out.put_i32(*v),
            Self::Long(v) => out.put_i64(*v),
            Self::Float(v) => out.put_f32(*v),
            Self::Double(v) => out.put_f64(*v),
            Self::String(v) => v.write_nbt(out)?,
            Self::ByteArray(v) => {
                if v.len() > MAX_NBT_BYTES {
                    return Err(rich_err("DFU byte array limit"));
                }
                out.put_i32(v.len() as i32);
                for b in v {
                    out.put_i8(*b);
                }
            }
            Self::IntArray(v) => {
                if v.len() > MAX_NBT_BYTES / 4 {
                    return Err(rich_err("DFU int array limit"));
                }
                out.put_i32(v.len() as i32);
                for b in v {
                    out.put_i32(*b);
                }
            }
            Self::LongArray(v) => {
                if v.len() > MAX_NBT_BYTES / 8 {
                    return Err(rich_err("DFU long array limit"));
                }
                out.put_i32(v.len() as i32);
                for b in v {
                    out.put_i64(*b);
                }
            }
            Self::Compound(v) => {
                if v.len() > MAX_LIST {
                    return Err(rich_err("DFU compound field limit"));
                }
                for (k, v) in v {
                    out.put_u8(v.kind());
                    k.write_nbt(out)?;
                    v.write_body(out, depth + 1, budget)?;
                }
                out.put_u8(0);
            }
            Self::List(v) => {
                if v.len() > MAX_LIST {
                    return Err(rich_err("DFU list limit"));
                }
                let first = v.first().map_or(0, DfuNbt::kind);
                let kind = if v.iter().all(|x| x.kind() == first) {
                    first
                } else {
                    10
                };
                out.put_u8(kind);
                out.put_i32(v.len() as i32);
                for x in v {
                    // 26.3 ListTag.wrapIfNeeded: compound encoding wraps
                    // non-compounds and compounds with a single empty key.
                    let wrap = kind == 10
                        && (!matches!(x, Self::Compound(_))
                            || matches!(x,Self::Compound(c) if c.len()==1&&c.contains_key(&JavaString(Vec::new()))));
                    if wrap {
                        rich_depth(depth + 1)?;
                        *budget = budget
                            .checked_sub(1)
                            .ok_or_else(|| rich_err("DFU node limit"))?;
                        out.put_u8(x.kind());
                        out.put_u16(0);
                        x.write_body(out, depth + 2, budget)?;
                        out.put_u8(0);
                    } else {
                        x.write_body(out, depth + 1, budget)?;
                    }
                }
            }
        }
        if out.len() > MAX_INVENTORY_BODY {
            return Err(rich_err("DFU output limit"));
        }
        Ok(())
    }
    fn read_body(
        r: &mut PacketReader<'_>,
        kind: u8,
        depth: usize,
        budget: &mut usize,
    ) -> ProtocolResult<Self> {
        rich_depth(depth)?;
        *budget = budget
            .checked_sub(1)
            .ok_or_else(|| rich_err("DFU node limit"))?;
        Ok(match kind {
            1 => Self::Byte(r.read_i8()?),
            2 => Self::Short(r.read_i16()?),
            3 => Self::Int(r.read_i32()?),
            4 => Self::Long(r.read_i64()?),
            5 => Self::Float(r.read_f32()?),
            6 => Self::Double(r.read_f64()?),
            7 => {
                let n = nbt_count(r, MAX_NBT_BYTES)?;
                Self::ByteArray(r.read_bytes(n)?.iter().map(|&v| v as i8).collect())
            }
            8 => Self::String(JavaString::read_nbt(r)?),
            9 => {
                let tag = r.read_u8()?;
                let n = nbt_count(r, MAX_LIST)?;
                if tag > 12 || (tag == 0 && n != 0) {
                    return Err(rich_err("DFU list tag"));
                }
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    let mut x = Self::read_body(r, tag, depth + 1, budget)?;
                    let inner = match &mut x {
                        Self::Compound(c) if tag == 10 && c.len() == 1 => {
                            c.remove(&JavaString(Vec::new()))
                        }
                        _ => None,
                    };
                    if let Some(inner) = inner {
                        x = inner;
                    }
                    v.push(x);
                }
                Self::List(v)
            }
            10 => {
                let mut v = BTreeMap::new();
                loop {
                    let tag = r.read_u8()?;
                    if tag == 0 {
                        break;
                    }
                    if v.len() >= MAX_LIST {
                        return Err(rich_err("DFU compound field limit"));
                    }
                    let key = JavaString::read_nbt(r)?;
                    let value = Self::read_body(r, tag, depth + 1, budget)?;
                    if v.insert(key, value).is_some() {
                        return Err(rich_err("duplicate DFU compound key"));
                    }
                }
                Self::Compound(v)
            }
            11 => {
                let n = nbt_count(r, MAX_NBT_BYTES / 4)?;
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    v.push(r.read_i32()?);
                }
                Self::IntArray(v)
            }
            12 => {
                let n = nbt_count(r, MAX_NBT_BYTES / 8)?;
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    v.push(r.read_i64()?);
                }
                Self::LongArray(v)
            }
            other => return Err(invalid("DFU NBT tag", i32::from(other))),
        })
    }
    fn bounded_clone(&self) -> ProtocolResult<Self> {
        let mut budget = MAX_RICH_NODES;
        self.clone_at(0, &mut budget)
    }
    pub(super) fn clone_at(&self, depth: usize, budget: &mut usize) -> ProtocolResult<Self> {
        rich_depth(depth)?;
        *budget = budget
            .checked_sub(1)
            .ok_or_else(|| rich_err("DFU node limit"))?;
        Ok(match self {
            Self::List(v) => {
                if v.len() > MAX_LIST {
                    return Err(rich_err("DFU list clone limit"));
                }
                Self::List(
                    v.iter()
                        .map(|x| x.clone_at(depth + 1, budget))
                        .collect::<ProtocolResult<Vec<_>>>()?,
                )
            }
            Self::Compound(v) => {
                if v.len() > MAX_LIST {
                    return Err(rich_err("DFU compound clone limit"));
                }
                Self::Compound(
                    v.iter()
                        .map(|(k, x)| Ok((k.clone(), x.clone_at(depth + 1, budget)?)))
                        .collect::<ProtocolResult<DfuFields>>()?,
                )
            }
            Self::ByteArray(v) => {
                if v.len() > MAX_NBT_BYTES {
                    return Err(rich_err("DFU byte array clone limit"));
                }
                Self::ByteArray(v.clone())
            }
            Self::IntArray(v) => {
                if v.len() > MAX_NBT_BYTES / 4 {
                    return Err(rich_err("DFU int array clone limit"));
                }
                Self::IntArray(v.clone())
            }
            Self::LongArray(v) => {
                if v.len() > MAX_NBT_BYTES / 8 {
                    return Err(rich_err("DFU long array clone limit"));
                }
                Self::LongArray(v.clone())
            }
            Self::String(v) => {
                if v.0.len() > u16::MAX as usize {
                    return Err(rich_err("DFU string clone limit"));
                }
                Self::String(v.clone())
            }
            Self::Byte(n) => Self::Byte(*n),
            Self::Short(n) => Self::Short(*n),
            Self::Int(n) => Self::Int(*n),
            Self::Long(n) => Self::Long(*n),
            Self::Float(n) => Self::Float(*n),
            Self::Double(n) => Self::Double(*n),
        })
    }
    pub(super) fn write_network(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        let mut budget = MAX_RICH_NODES;
        self.write_value(&mut tmp, 0, &mut budget)?;
        if tmp.len() > MAX_NBT_BYTES {
            return Err(ProtocolError::LengthExceedsLimit {
                len: tmp.len(),
                max: MAX_NBT_BYTES,
            });
        }
        ensure_append(out, tmp.len())?;
        out.extend_from_slice(&tmp);
        Ok(())
    }
    pub(super) fn read_network(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let before = r.remaining_slice();
        scan_nbt(r)?;
        let n = before.len() - r.remaining();
        let mut rr = PacketReader::new(&before[..n]);
        let tag = rr.read_u8()?;
        let mut budget = MAX_RICH_NODES;
        let v = Self::read_body(&mut rr, tag, 0, &mut budget)?;
        if !rr.is_empty() {
            return Err(rich_err("DFU NBT trailing bytes"));
        }
        Ok(v)
    }
    pub(super) fn string(s: &str) -> Self {
        Self::String(JavaString::from_text(s))
    }
    pub(super) fn into_string(self) -> ProtocolResult<JavaString> {
        if let Self::String(s) = self {
            Ok(s)
        } else {
            Err(rich_err("expected DFU string"))
        }
    }
    pub(super) fn into_scalar(self) -> ProtocolResult<String> {
        self.into_string()?.to_scalar_string()
    }
    pub(super) fn into_id(self) -> ProtocolResult<Identifier> {
        Identifier::parse(&self.into_scalar()?)
    }
    pub(super) fn into_map(self) -> ProtocolResult<DfuFields> {
        if let Self::Compound(m) = self {
            Ok(m)
        } else {
            Err(rich_err("expected DFU compound"))
        }
    }
    pub(super) fn into_list(self) -> ProtocolResult<Vec<DfuNbt>> {
        // Array tags may encode DFU numeric lists. Check length before
        // expanding packed elements into allocated semantic enum nodes.
        if let Self::List(v) = self {
            if v.len() > MAX_LIST {
                return Err(rich_err("DFU list limit"));
            }
            Ok(v)
        } else if let Self::ByteArray(v) = self {
            if v.len() > MAX_LIST {
                return Err(rich_err("DFU byte list limit"));
            }
            Ok(v.into_iter().map(Self::Byte).collect())
        } else if let Self::IntArray(v) = self {
            if v.len() > MAX_LIST {
                return Err(rich_err("DFU int list limit"));
            }
            Ok(v.into_iter().map(Self::Int).collect())
        } else if let Self::LongArray(v) = self {
            if v.len() > MAX_LIST {
                return Err(rich_err("DFU long list limit"));
            }
            Ok(v.into_iter().map(Self::Long).collect())
        } else {
            Err(rich_err("expected DFU list"))
        }
    }
    fn into_bool(self) -> ProtocolResult<bool> {
        if let Self::Byte(0) = self {
            Ok(false)
        } else if let Self::Byte(1) = self {
            Ok(true)
        } else {
            Err(rich_err("expected strict DFU boolean"))
        }
    }
    pub(super) fn into_int(self) -> ProtocolResult<i32> {
        if let Self::Byte(v) = self {
            Ok(i32::from(v))
        } else if let Self::Short(v) = self {
            Ok(i32::from(v))
        } else if let Self::Int(v) = self {
            Ok(v)
        } else if let Self::Long(v) = self {
            i32::try_from(v).map_err(|_| rich_err("DFU int overflow"))
        } else {
            Err(rich_err("expected DFU integer"))
        }
    }
    fn into_float(self) -> ProtocolResult<f32> {
        let v = if let Self::Byte(v) = self {
            v as f32
        } else if let Self::Short(v) = self {
            v as f32
        } else if let Self::Int(v) = self {
            v as f32
        } else if let Self::Long(v) = self {
            v as f32
        } else if let Self::Float(v) = self {
            v
        } else if let Self::Double(v) = self {
            v as f32
        } else {
            return Err(rich_err("expected DFU float"));
        };
        finite(v, "DFU float")
    }
}
pub(super) fn put_field(m: &mut DfuFields, key: &str, v: DfuNbt) {
    m.insert(JavaString::from_text(key), v);
}
pub(super) fn take_field(m: &mut DfuFields, key: &str) -> Option<DfuNbt> {
    m.remove(&JavaString::from_text(key))
}
pub(super) fn required_field(m: &mut DfuFields, key: &str) -> ProtocolResult<DfuNbt> {
    take_field(m, key).ok_or_else(|| rich_err(format!("missing DFU field {key}")))
}
pub(super) fn has_field(m: &DfuFields, key: &str) -> bool {
    m.contains_key(&JavaString::from_text(key))
}
pub(super) fn strict_fields(m: &DfuFields) -> ProtocolResult<()> {
    if m.is_empty() {
        Ok(())
    } else {
        Err(rich_err("unsupported or extra DFU field"))
    }
}
pub(super) fn dstring(m: &mut DfuFields, key: &str) -> ProtocolResult<JavaString> {
    required_field(m, key)?.into_string()
}
pub(super) fn did(m: &mut DfuFields, key: &str) -> ProtocolResult<Identifier> {
    required_field(m, key)?.into_id()
}
pub(super) fn dbool(m: &mut DfuFields, key: &str) -> ProtocolResult<Option<bool>> {
    take_field(m, key).map(DfuNbt::into_bool).transpose()
}
pub(super) fn optional_component(
    m: &mut DfuFields,
    key: &str,
    depth: usize,
) -> ProtocolResult<Option<Box<TextComponent>>> {
    take_field(m, key)
        .map(|v| TextComponent::from_dfu(v, depth + 1).map(Box::new))
        .transpose()
}
pub(super) fn set_optional_component(
    m: &mut DfuFields,
    key: &str,
    v: Option<&TextComponent>,
    depth: usize,
) -> ProtocolResult<()> {
    if let Some(v) = v {
        put_field(m, key, v.to_dfu(depth + 1)?);
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextColor {
    Named(String),
    Rgb(u32),
}
impl TextColor {
    fn from_name(s: String) -> ProtocolResult<Self> {
        if let Some(hex) = s.strip_prefix('#') {
            if hex.is_empty() || hex.len() > 6 || !hex.bytes().all(|v| v.is_ascii_hexdigit()) {
                return Err(rich_err("invalid text color"));
            }
            return Ok(Self::Rgb(
                u32::from_str_radix(hex, 16).map_err(|_| rich_err("invalid text color"))?,
            ));
        }
        if [
            "black",
            "dark_blue",
            "dark_green",
            "dark_aqua",
            "dark_red",
            "dark_purple",
            "gold",
            "gray",
            "dark_gray",
            "blue",
            "green",
            "aqua",
            "red",
            "light_purple",
            "yellow",
            "white",
        ]
        .contains(&s.as_str())
        {
            Ok(Self::Named(s))
        } else {
            Err(rich_err("unknown named color"))
        }
    }
    fn to_value(&self) -> ProtocolResult<DfuNbt> {
        match self {
            Self::Named(s) => {
                Self::from_name(s.clone())?;
                Ok(DfuNbt::string(s))
            }
            Self::Rgb(rgb) => {
                if *rgb > 0xffffff {
                    return Err(rich_err("RGB range"));
                }
                Ok(DfuNbt::string(&format!("#{rgb:06X}")))
            }
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum TextClick {
    OpenUrl(String),
    RunCommand(JavaString),
    SuggestCommand(JavaString),
    ChangePage(i32),
    CopyToClipboard(JavaString),
    Custom {
        id: Identifier,
        payload: Option<DfuNbt>,
    },
}
#[derive(Debug, Clone, PartialEq)]
pub enum TextHover {
    ShowText(Box<TextComponent>),
    ShowEntity {
        entity: Identifier,
        uuid: Uuid,
        name: Option<Box<TextComponent>>,
    },
    ShowItem(HoverItem),
}
#[derive(Debug, Clone, PartialEq)]
pub struct HoverItem {
    pub item: Identifier,
    pub count: u8,
    pub components: PersistentComponentPatch,
}
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TextStyle {
    pub color: Option<TextColor>,
    pub shadow_color: Option<i32>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underlined: Option<bool>,
    pub strikethrough: Option<bool>,
    pub obfuscated: Option<bool>,
    pub click_event: Option<TextClick>,
    pub hover_event: Option<TextHover>,
    pub insertion: Option<JavaString>,
    pub font: Option<Identifier>,
}
#[derive(Debug, Clone, PartialEq)]
pub enum TextArgument {
    String(JavaString),
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Component(Box<TextComponent>),
}
#[derive(Debug, Clone, PartialEq)]
pub enum TextContent {
    Literal(JavaString),
    Translatable {
        key: JavaString,
        fallback: Option<JavaString>,
        with: Vec<TextArgument>,
    },
    Keybind(JavaString),
    Score {
        name: JavaString,
        objective: JavaString,
    },
    Selector {
        selector: JavaString,
        separator: Option<Box<TextComponent>>,
    },
    NbtStorage {
        path: JavaString,
        storage: Identifier,
        interpret: bool,
        plain: bool,
        separator: Option<Box<TextComponent>>,
    },
    AtlasSprite {
        atlas: Identifier,
        sprite: Identifier,
        fallback: Option<Box<TextComponent>>,
    },
}
#[derive(Debug, Clone, PartialEq)]
pub struct TextComponent {
    pub content: TextContent,
    pub style: TextStyle,
    pub extra: Vec<TextComponent>,
}
impl TextArgument {
    pub(super) fn to_dfu(&self, depth: usize) -> ProtocolResult<DfuNbt> {
        Ok(match self {
            Self::String(v) => DfuNbt::String(v.clone()),
            Self::Byte(v) => DfuNbt::Byte(*v),
            Self::Short(v) => DfuNbt::Short(*v),
            Self::Int(v) => DfuNbt::Int(*v),
            Self::Long(v) => DfuNbt::Long(*v),
            Self::Float(v) => DfuNbt::Float(finite(*v, "translation argument")?),
            Self::Double(v) => {
                if !v.is_finite() {
                    return Err(rich_err("translation double"));
                }
                DfuNbt::Double(*v)
            }
            // ComponentSerialization may collapse literal content to an
            // identical primitive string; preserve semantic value.
            Self::Component(v) => v.to_dfu(depth + 1)?,
        })
    }
    pub(super) fn from_dfu(value: DfuNbt, depth: usize) -> ProtocolResult<Self> {
        if let DfuNbt::String(v) = value {
            Ok(Self::String(v))
        } else if let DfuNbt::Byte(v) = value {
            Ok(Self::Byte(v))
        } else if let DfuNbt::Short(v) = value {
            Ok(Self::Short(v))
        } else if let DfuNbt::Int(v) = value {
            Ok(Self::Int(v))
        } else if let DfuNbt::Long(v) = value {
            Ok(Self::Long(v))
        } else if let DfuNbt::Float(v) = value {
            Ok(Self::Float(finite(v, "translation argument")?))
        } else if let DfuNbt::Double(v) = value {
            if !v.is_finite() {
                return Err(rich_err("translation double"));
            }
            Ok(Self::Double(v))
        } else if let DfuNbt::Compound(v) = value {
            Ok(Self::Component(Box::new(TextComponent::from_dfu(
                DfuNbt::Compound(v),
                depth + 1,
            )?)))
        } else if let DfuNbt::List(v) = value {
            Ok(Self::Component(Box::new(TextComponent::from_dfu(
                DfuNbt::List(v),
                depth + 1,
            )?)))
        } else {
            Err(rich_err("non-component translation argument array"))
        }
    }
}
pub(super) fn simple_selector(s: &JavaString) -> ProtocolResult<()> {
    let s = s.to_scalar_string()?;
    if ["@a", "@e", "@n", "@p", "@r", "@s"].contains(&s.as_str()) {
        Ok(())
    } else {
        Err(rich_err(
            "selector syntax needs native Brigadier compilation",
        ))
    }
}
pub(super) fn simple_nbt_path(s: &JavaString) -> ProtocolResult<()> {
    let s = s.to_scalar_string()?;
    if !s.is_empty()
        && s.split('.').all(|k| {
            !k.is_empty()
                && k.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
    {
        Ok(())
    } else {
        Err(rich_err(
            "NBT path syntax needs native Brigadier compilation",
        ))
    }
}
impl TextComponent {
    pub fn literal(s: &str) -> Self {
        Self {
            content: TextContent::Literal(JavaString::from_text(s)),
            style: TextStyle::default(),
            extra: Vec::new(),
        }
    }
    pub fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.to_dfu(0)?.write_network(out)
    }
    pub fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::from_dfu(DfuNbt::read_network(r)?, 0)
    }
    pub(super) fn to_dfu(&self, depth: usize) -> ProtocolResult<DfuNbt> {
        rich_depth(depth)?;
        if self.extra.len() > MAX_LIST {
            return Err(rich_err("text extra limit"));
        }
        if let (true, TextContent::Literal(v)) = (
            self.style == TextStyle::default() && self.extra.is_empty(),
            &self.content,
        ) {
            return Ok(DfuNbt::String(v.clone()));
        }
        let mut m = BTreeMap::new();
        match &self.content {
            TextContent::Literal(v) => put_field(&mut m, "text", DfuNbt::String(v.clone())),
            TextContent::Translatable {
                key,
                fallback,
                with,
            } => {
                put_field(&mut m, "translate", DfuNbt::String(key.clone()));
                if let Some(v) = fallback {
                    put_field(&mut m, "fallback", DfuNbt::String(v.clone()));
                }
                if with.len() > MAX_LIST {
                    return Err(rich_err("translation args limit"));
                }
                if !with.is_empty() {
                    put_field(
                        &mut m,
                        "with",
                        DfuNbt::List(
                            with.iter()
                                .map(|v| v.to_dfu(depth + 1))
                                .collect::<ProtocolResult<Vec<_>>>()?,
                        ),
                    );
                }
            }
            TextContent::Keybind(v) => put_field(&mut m, "keybind", DfuNbt::String(v.clone())),
            TextContent::Score { name, objective } => {
                let mut score = BTreeMap::new();
                put_field(&mut score, "name", DfuNbt::String(name.clone()));
                put_field(&mut score, "objective", DfuNbt::String(objective.clone()));
                put_field(&mut m, "score", DfuNbt::Compound(score));
            }
            TextContent::Selector {
                selector,
                separator,
            } => {
                simple_selector(selector)?;
                put_field(&mut m, "selector", DfuNbt::String(selector.clone()));
                set_optional_component(&mut m, "separator", separator.as_deref(), depth)?;
            }
            TextContent::NbtStorage {
                path,
                storage,
                interpret,
                plain,
                separator,
            } => {
                simple_nbt_path(path)?;
                put_field(&mut m, "nbt", DfuNbt::String(path.clone()));
                put_field(&mut m, "storage", DfuNbt::string(storage.as_str()));
                if *interpret {
                    put_field(&mut m, "interpret", DfuNbt::Byte(1));
                }
                if *plain {
                    put_field(&mut m, "plain", DfuNbt::Byte(1));
                }
                set_optional_component(&mut m, "separator", separator.as_deref(), depth)?;
            }
            TextContent::AtlasSprite {
                atlas,
                sprite,
                fallback,
            } => {
                put_field(&mut m, "object", DfuNbt::string("atlas"));
                if atlas.as_str() != "minecraft:blocks" {
                    put_field(&mut m, "atlas", DfuNbt::string(atlas.as_str()));
                }
                put_field(&mut m, "sprite", DfuNbt::string(sprite.as_str()));
                set_optional_component(&mut m, "fallback", fallback.as_deref(), depth)?;
            }
        }
        self.style.to_fields(&mut m, depth)?;
        if !self.extra.is_empty() {
            put_field(
                &mut m,
                "extra",
                DfuNbt::List(
                    self.extra
                        .iter()
                        .map(|v| v.to_dfu(depth + 1))
                        .collect::<ProtocolResult<Vec<_>>>()?,
                ),
            );
        }
        Ok(DfuNbt::Compound(m))
    }
    pub(super) fn from_dfu(value: DfuNbt, depth: usize) -> ProtocolResult<Self> {
        rich_depth(depth)?;
        let mut m = if let DfuNbt::String(v) = value {
            return Ok(Self {
                content: TextContent::Literal(v),
                style: TextStyle::default(),
                extra: Vec::new(),
            });
        } else if let DfuNbt::List(v) = value {
            if v.is_empty() || v.len() > MAX_LIST {
                return Err(rich_err("component list size"));
            }
            let mut i = v.into_iter();
            let mut first = Self::from_dfu(
                i.next().ok_or_else(|| rich_err("empty component list"))?,
                depth + 1,
            )?;
            for v in i {
                if first.extra.len() >= MAX_LIST {
                    return Err(rich_err("component list extra limit"));
                }
                first.extra.push(Self::from_dfu(v, depth + 1)?);
            }
            return Ok(first);
        } else if let DfuNbt::Compound(m) = value {
            m
        } else {
            return Err(rich_err("invalid rich component root"));
        };
        let style = TextStyle::from_fields(&mut m, depth)?;
        let extra = if let Some(v) = take_field(&mut m, "extra") {
            let values = v.into_list()?;
            if values.is_empty() || values.len() > MAX_LIST {
                return Err(rich_err("component extra limit"));
            }
            values
                .into_iter()
                .map(|v| Self::from_dfu(v, depth + 1))
                .collect::<ProtocolResult<Vec<_>>>()?
        } else {
            Vec::new()
        };
        let explicit = take_field(&mut m, "type")
            .map(DfuNbt::into_scalar)
            .transpose()?;
        let mut present = Vec::new();
        for (field, ty) in [
            ("text", "text"),
            ("translate", "translatable"),
            ("keybind", "keybind"),
            ("score", "score"),
            ("selector", "selector"),
            ("nbt", "nbt"),
            ("object", "object"),
        ] {
            if has_field(&m, field) {
                present.push(ty);
            }
        }
        if present.len() != 1 {
            return Err(rich_err("ambiguous or unsupported component content"));
        }
        if explicit.as_deref().is_some_and(|ty| ty != present[0]) {
            return Err(rich_err("component type disagrees with content"));
        }
        let content = match present[0] {
            "text" => TextContent::Literal(dstring(&mut m, "text")?),
            "translatable" => {
                let key = dstring(&mut m, "translate")?;
                let fallback = take_field(&mut m, "fallback")
                    .map(DfuNbt::into_string)
                    .transpose()?;
                let with = if let Some(v) = take_field(&mut m, "with") {
                    let v = v.into_list()?;
                    if v.len() > MAX_LIST {
                        return Err(rich_err("translation args limit"));
                    }
                    v.into_iter()
                        .map(|v| TextArgument::from_dfu(v, depth + 1))
                        .collect::<ProtocolResult<Vec<_>>>()?
                } else {
                    Vec::new()
                };
                TextContent::Translatable {
                    key,
                    fallback,
                    with,
                }
            }
            "keybind" => TextContent::Keybind(dstring(&mut m, "keybind")?),
            "score" => {
                let mut score = required_field(&mut m, "score")?.into_map()?;
                let name = dstring(&mut score, "name")?;
                let objective = dstring(&mut score, "objective")?;
                strict_fields(&score)?;
                TextContent::Score { name, objective }
            }
            "selector" => {
                let selector = dstring(&mut m, "selector")?;
                simple_selector(&selector)?;
                let separator = optional_component(&mut m, "separator", depth)?;
                TextContent::Selector {
                    selector,
                    separator,
                }
            }
            "nbt" => {
                let path = dstring(&mut m, "nbt")?;
                simple_nbt_path(&path)?;
                if has_field(&m, "block") || has_field(&m, "entity") {
                    return Err(rich_err(
                        "compiled NBT source requires native coordinate/selector codec",
                    ));
                }
                let storage = did(&mut m, "storage")?;
                if take_field(&mut m, "source")
                    .map(DfuNbt::into_scalar)
                    .transpose()?
                    .is_some_and(|source| source != "storage")
                {
                    return Err(rich_err("NBT source mismatch"));
                }
                let interpret = dbool(&mut m, "interpret")?.unwrap_or(false);
                let plain = dbool(&mut m, "plain")?.unwrap_or(false);
                TextContent::NbtStorage {
                    path,
                    storage,
                    interpret,
                    plain,
                    separator: optional_component(&mut m, "separator", depth)?,
                }
            }
            "object" => {
                let kind = required_field(&mut m, "object")?.into_scalar()?;
                if kind != "atlas" {
                    return Err(rich_err("unsupported object profile codec"));
                }
                let atlas = take_field(&mut m, "atlas")
                    .map(DfuNbt::into_id)
                    .transpose()?
                    .unwrap_or(Identifier::minecraft("blocks")?);
                let sprite = did(&mut m, "sprite")?;
                TextContent::AtlasSprite {
                    atlas,
                    sprite,
                    fallback: optional_component(&mut m, "fallback", depth)?,
                }
            }
            _ => return Err(rich_err("unknown component content")),
        };
        strict_fields(&m)?;
        Ok(Self {
            content,
            style,
            extra,
        })
    }
}
pub(super) fn parse_shadow(v: DfuNbt) -> ProtocolResult<i32> {
    if let DfuNbt::List(values) = v {
        if values.len() != 4 {
            return Err(rich_err("ARGB vector length"));
        }
        let c = values
            .into_iter()
            .map(DfuNbt::into_float)
            .collect::<ProtocolResult<Vec<_>>>()?;
        if c.iter().any(|v| !(0.0..=1.0).contains(v)) {
            return Err(rich_err("ARGB vector range"));
        }
        let channel = |v: f32| ((v * 255.0).floor() as u32) & 255;
        Ok(
            ((channel(c[3]) << 24) | (channel(c[0]) << 16) | (channel(c[1]) << 8) | channel(c[2]))
                as i32,
        )
    } else {
        v.into_int()
    }
}
impl TextStyle {
    fn to_fields(&self, m: &mut DfuFields, depth: usize) -> ProtocolResult<()> {
        if let Some(v) = &self.color {
            put_field(m, "color", v.to_value()?);
        }
        if let Some(v) = self.shadow_color {
            put_field(m, "shadow_color", DfuNbt::Int(v));
        }
        for (key, value) in [
            ("bold", self.bold),
            ("italic", self.italic),
            ("underlined", self.underlined),
            ("strikethrough", self.strikethrough),
            ("obfuscated", self.obfuscated),
        ] {
            if let Some(v) = value {
                put_field(m, key, DfuNbt::Byte(i8::from(v)));
            }
        }
        if let Some(v) = &self.click_event {
            put_field(m, "click_event", v.to_dfu()?);
        }
        if let Some(v) = &self.hover_event {
            put_field(m, "hover_event", v.to_dfu(depth + 1)?);
        }
        if let Some(v) = &self.insertion {
            put_field(m, "insertion", DfuNbt::String(v.clone()));
        }
        if let Some(v) = &self.font {
            put_field(m, "font", DfuNbt::string(v.as_str()));
        }
        Ok(())
    }
    fn from_fields(m: &mut DfuFields, depth: usize) -> ProtocolResult<Self> {
        Ok(Self {
            color: take_field(m, "color")
                .map(|v| TextColor::from_name(v.into_scalar()?))
                .transpose()?,
            shadow_color: take_field(m, "shadow_color")
                .map(parse_shadow)
                .transpose()?,
            bold: dbool(m, "bold")?,
            italic: dbool(m, "italic")?,
            underlined: dbool(m, "underlined")?,
            strikethrough: dbool(m, "strikethrough")?,
            obfuscated: dbool(m, "obfuscated")?,
            click_event: take_field(m, "click_event")
                .map(TextClick::from_dfu)
                .transpose()?,
            hover_event: take_field(m, "hover_event")
                .map(|v| TextHover::from_dfu(v, depth + 1))
                .transpose()?,
            insertion: take_field(m, "insertion")
                .map(DfuNbt::into_string)
                .transpose()?,
            font: take_field(m, "font").map(DfuNbt::into_id).transpose()?,
        })
    }
}
pub(super) fn check_url(url: &str) -> ProtocolResult<()> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(rich_err("unsupported URL scheme"));
    };
    if !["http", "https"].contains(&scheme.to_ascii_lowercase().as_str())
        || rest.is_empty()
        || !url.is_ascii()
    {
        return Err(rich_err("invalid/unverified URI"));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(rich_err("unsupported URI authority"));
    }
    let port = if let Some(bracket) = authority.strip_prefix('[') {
        let (host, suffix) = bracket
            .split_once(']')
            .ok_or_else(|| rich_err("invalid IPv6 URI"))?;
        host.parse::<std::net::Ipv6Addr>()
            .map_err(|_| rich_err("invalid IPv6 URI"))?;
        if suffix.is_empty() {
            None
        } else {
            Some(
                suffix
                    .strip_prefix(':')
                    .ok_or_else(|| rich_err("invalid IPv6 URI port"))?,
            )
        }
    } else {
        let (host, port) = authority
            .split_once(':')
            .map_or((authority, None), |(h, p)| (h, Some(p)));
        if host.is_empty()
            || host.split('.').any(|p| {
                p.is_empty()
                    || p.starts_with('-')
                    || p.ends_with('-')
                    || !p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return Err(rich_err("unsupported URI hostname"));
        }
        port
    };
    if port.is_some_and(|port| port.is_empty() || port.parse::<u16>().ok().is_none_or(|p| p == 0)) {
        return Err(rich_err("invalid URI port"));
    }
    if rest.matches('#').count() > 1 {
        return Err(rich_err("invalid URI fragment"));
    }
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            if i + 2 >= bytes.len()
                || !bytes[i + 1].is_ascii_hexdigit()
                || !bytes[i + 2].is_ascii_hexdigit()
            {
                return Err(rich_err("invalid URI percent escape"));
            }
            i += 3;
            continue;
        }
        if !b.is_ascii_alphanumeric() && !b"-._~:/?#[]!$&'()*+,;=".contains(&b) {
            return Err(rich_err("unsupported URI character"));
        }
        i += 1;
    }
    Ok(())
}
pub(super) fn check_chat_string(v: &JavaString) -> ProtocolResult<()> {
    if v.0.len() > DEFAULT_MAX_STRING_CHARS || v.0.iter().any(|&v| v < 32 || v == 127) {
        return Err(rich_err("invalid click command string"));
    }
    Ok(())
}
impl TextClick {
    pub(super) fn to_dfu(&self) -> ProtocolResult<DfuNbt> {
        let mut m = BTreeMap::new();
        let action = match self {
            Self::OpenUrl(url) => {
                check_url(url)?;
                put_field(&mut m, "url", DfuNbt::string(url));
                "open_url"
            }
            Self::RunCommand(v) => {
                check_chat_string(v)?;
                put_field(&mut m, "command", DfuNbt::String(v.clone()));
                "run_command"
            }
            Self::SuggestCommand(v) => {
                check_chat_string(v)?;
                put_field(&mut m, "command", DfuNbt::String(v.clone()));
                "suggest_command"
            }
            Self::ChangePage(page) => {
                positive(*page, "click page")?;
                put_field(&mut m, "page", DfuNbt::Int(*page));
                "change_page"
            }
            Self::CopyToClipboard(v) => {
                put_field(&mut m, "value", DfuNbt::String(v.clone()));
                "copy_to_clipboard"
            }
            Self::Custom { id, payload } => {
                put_field(&mut m, "id", DfuNbt::string(id.as_str()));
                if let Some(v) = payload {
                    put_field(&mut m, "payload", v.bounded_clone()?);
                }
                "custom"
            }
        };
        put_field(&mut m, "action", DfuNbt::string(action));
        Ok(DfuNbt::Compound(m))
    }
    pub(super) fn from_dfu(v: DfuNbt) -> ProtocolResult<Self> {
        let mut m = v.into_map()?;
        let action = required_field(&mut m, "action")?.into_scalar()?;
        let out = match action.as_str() {
            "open_url" => {
                let url = required_field(&mut m, "url")?.into_scalar()?;
                check_url(&url)?;
                Self::OpenUrl(url)
            }
            "run_command" => {
                let v = dstring(&mut m, "command")?;
                check_chat_string(&v)?;
                Self::RunCommand(v)
            }
            "suggest_command" => {
                let v = dstring(&mut m, "command")?;
                check_chat_string(&v)?;
                Self::SuggestCommand(v)
            }
            "change_page" => Self::ChangePage(positive(
                required_field(&mut m, "page")?.into_int()?,
                "click page",
            )?),
            "copy_to_clipboard" => Self::CopyToClipboard(dstring(&mut m, "value")?),
            "custom" => Self::Custom {
                id: did(&mut m, "id")?,
                payload: take_field(&mut m, "payload"),
            },
            "open_file" => return Err(rich_err("Java disallows open_file from server")),
            "show_dialog" => return Err(rich_err("show_dialog needs registry-aware Dialog.CODEC")),
            _ => return Err(rich_err("unsupported click event")),
        };
        strict_fields(&m)?;
        Ok(out)
    }
}
pub(super) fn uuid_to_dfu(u: Uuid) -> DfuNbt {
    let bytes = u.as_bytes();
    DfuNbt::IntArray(
        (0..4)
            .map(|i| {
                i32::from_be_bytes([
                    bytes[4 * i],
                    bytes[4 * i + 1],
                    bytes[4 * i + 2],
                    bytes[4 * i + 3],
                ])
            })
            .collect(),
    )
}
pub(super) fn uuid_from_dfu(v: DfuNbt) -> ProtocolResult<Uuid> {
    if let DfuNbt::IntArray(v) = v {
        if v.len() != 4 {
            return Err(rich_err("invalid UUID tag"));
        }
        let mut bytes = [0; 16];
        for (i, n) in v.into_iter().enumerate() {
            bytes[4 * i..4 * i + 4].copy_from_slice(&n.to_be_bytes());
        }
        Ok(Uuid::from_bytes(bytes))
    } else if let DfuNbt::String(v) = v {
        Uuid::parse_str(&v.to_scalar_string()?).map_err(|_| rich_err("invalid UUID"))
    } else {
        Err(rich_err("invalid UUID tag"))
    }
}
impl TextHover {
    pub(super) fn to_dfu(&self, depth: usize) -> ProtocolResult<DfuNbt> {
        rich_depth(depth)?;
        let mut m = BTreeMap::new();
        let action = match self {
            Self::ShowText(v) => {
                put_field(&mut m, "value", v.to_dfu(depth + 1)?);
                "show_text"
            }
            Self::ShowEntity { entity, uuid, name } => {
                if crate::generated::registries::entity_type::by_name(entity.as_str()).is_none() {
                    return Err(rich_err("unknown hover entity ID"));
                }
                put_field(&mut m, "id", DfuNbt::string(entity.as_str()));
                put_field(&mut m, "uuid", uuid_to_dfu(*uuid));
                set_optional_component(&mut m, "name", name.as_deref(), depth)?;
                "show_entity"
            }
            Self::ShowItem(v) => {
                v.to_fields(&mut m, depth + 1)?;
                "show_item"
            }
        };
        put_field(&mut m, "action", DfuNbt::string(action));
        Ok(DfuNbt::Compound(m))
    }
    pub(super) fn from_dfu(v: DfuNbt, depth: usize) -> ProtocolResult<Self> {
        rich_depth(depth)?;
        let mut m = v.into_map()?;
        let action = required_field(&mut m, "action")?.into_scalar()?;
        let out = match action.as_str() {
            "show_text" => Self::ShowText(Box::new(TextComponent::from_dfu(
                required_field(&mut m, "value")?,
                depth + 1,
            )?)),
            "show_entity" => {
                let entity = did(&mut m, "id")?;
                if crate::generated::registries::entity_type::by_name(entity.as_str()).is_none() {
                    return Err(rich_err("unknown hover entity ID"));
                }
                let uuid = uuid_from_dfu(required_field(&mut m, "uuid")?)?;
                Self::ShowEntity {
                    entity,
                    uuid,
                    name: optional_component(&mut m, "name", depth)?,
                }
            }
            "show_item" => Self::ShowItem(HoverItem::from_fields(&mut m, depth + 1)?),
            _ => return Err(rich_err("unsupported hover event")),
        };
        strict_fields(&m)?;
        Ok(out)
    }
}
// Verified subset of persistent DFU component value codecs used by show_item
// and exact ItemPredicate. Never use binary STREAM_CODEC bytes as DFU NBT.
#[derive(Debug, Clone, PartialEq)]
pub enum PersistentComponentValue {
    MaxStackSize(i32),
    MaxDamage(i32),
    Damage(i32),
    Unbreakable,
    CustomName(Box<TextComponent>),
    ItemName(Box<TextComponent>),
    Lore(Vec<TextComponent>),
    ItemModel(Identifier),
    EnchantmentGlintOverride(bool),
    RepairCost(i32),
}
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PersistentComponentPatch {
    pub values: Vec<PersistentComponentValue>,
    pub removed: Vec<Identifier>,
}
impl PersistentComponentValue {
    fn key(&self) -> &'static str {
        match self {
            Self::MaxStackSize(_) => "minecraft:max_stack_size",
            Self::MaxDamage(_) => "minecraft:max_damage",
            Self::Damage(_) => "minecraft:damage",
            Self::Unbreakable => "minecraft:unbreakable",
            Self::CustomName(_) => "minecraft:custom_name",
            Self::ItemName(_) => "minecraft:item_name",
            Self::Lore(_) => "minecraft:lore",
            Self::ItemModel(_) => "minecraft:item_model",
            Self::EnchantmentGlintOverride(_) => "minecraft:enchantment_glint_override",
            Self::RepairCost(_) => "minecraft:repair_cost",
        }
    }
    pub(super) fn to_dfu(&self, depth: usize) -> ProtocolResult<DfuNbt> {
        rich_depth(depth)?;
        Ok(match self {
            Self::MaxStackSize(v) => {
                if !(1..=99).contains(v) {
                    return Err(invalid("max stack size", *v));
                }
                DfuNbt::Int(*v)
            }
            Self::MaxDamage(v) => DfuNbt::Int(positive(*v, "max damage")?),
            Self::Damage(v) => DfuNbt::Int(nonnegative(*v, "damage")?),
            Self::RepairCost(v) => DfuNbt::Int(nonnegative(*v, "repair cost")?),
            Self::Unbreakable => DfuNbt::Compound(BTreeMap::new()),
            Self::CustomName(v) | Self::ItemName(v) => v.to_dfu(depth + 1)?,
            Self::Lore(v) => {
                if v.len() > MAX_LORE {
                    return Err(rich_err("lore length"));
                }
                DfuNbt::List(
                    v.iter()
                        .map(|v| v.to_dfu(depth + 1))
                        .collect::<ProtocolResult<Vec<_>>>()?,
                )
            }
            Self::ItemModel(v) => DfuNbt::string(v.as_str()),
            Self::EnchantmentGlintOverride(v) => DfuNbt::Byte(i8::from(*v)),
        })
    }
    pub(super) fn from_dfu(key: &Identifier, v: DfuNbt, depth: usize) -> ProtocolResult<Self> {
        rich_depth(depth)?;
        Ok(match key.as_str() {
            "minecraft:max_stack_size" => {
                let v = v.into_int()?;
                if !(1..=99).contains(&v) {
                    return Err(invalid("max stack size", v));
                }
                Self::MaxStackSize(v)
            }
            "minecraft:max_damage" => Self::MaxDamage(positive(v.into_int()?, "max damage")?),
            "minecraft:damage" => Self::Damage(nonnegative(v.into_int()?, "damage")?),
            "minecraft:repair_cost" => Self::RepairCost(nonnegative(v.into_int()?, "repair cost")?),
            "minecraft:unbreakable" => {
                strict_fields(&v.into_map()?)?;
                Self::Unbreakable
            }
            "minecraft:custom_name" => {
                Self::CustomName(Box::new(TextComponent::from_dfu(v, depth + 1)?))
            }
            "minecraft:item_name" => {
                Self::ItemName(Box::new(TextComponent::from_dfu(v, depth + 1)?))
            }
            "minecraft:lore" => {
                let values = v.into_list()?;
                if values.len() > MAX_LORE {
                    return Err(rich_err("lore length"));
                }
                Self::Lore(
                    values
                        .into_iter()
                        .map(|v| TextComponent::from_dfu(v, depth + 1))
                        .collect::<ProtocolResult<Vec<_>>>()?,
                )
            }
            "minecraft:item_model" => Self::ItemModel(v.into_id()?),
            "minecraft:enchantment_glint_override" => {
                Self::EnchantmentGlintOverride(v.into_bool()?)
            }
            _ => {
                return Err(rich_err(format!(
                    "unverified persistent component {}",
                    key.as_str()
                )));
            }
        })
    }
}
impl PersistentComponentPatch {
    pub(super) fn to_dfu(&self, depth: usize) -> ProtocolResult<DfuNbt> {
        Self::fields_to_dfu(&self.values, &self.removed, depth)
    }
    pub(super) fn fields_to_dfu(
        values: &[PersistentComponentValue],
        removed: &[Identifier],
        depth: usize,
    ) -> ProtocolResult<DfuNbt> {
        rich_depth(depth)?;
        if values.len() + removed.len() > MAX_PATCH {
            return Err(rich_err("persistent patch limit"));
        }
        let mut seen = BTreeSet::new();
        let mut m = BTreeMap::new();
        for v in values {
            if !seen.insert(v.key().to_owned()) {
                return Err(rich_err("duplicate persistent component"));
            }
            put_field(&mut m, v.key(), v.to_dfu(depth + 1)?);
        }
        for id in removed {
            let key = id.as_str();
            if !known_persistent_key(key) || !seen.insert(key.to_owned()) {
                return Err(rich_err("unknown/duplicate persistent component removal"));
            }
            put_field(
                &mut m,
                &format!("!{key}"),
                DfuNbt::Compound(BTreeMap::new()),
            );
        }
        Ok(DfuNbt::Compound(m))
    }
    pub(super) fn from_dfu(v: DfuNbt, depth: usize) -> ProtocolResult<Self> {
        rich_depth(depth)?;
        let m = v.into_map()?;
        if m.len() > MAX_PATCH {
            return Err(rich_err("persistent patch limit"));
        }
        let mut out = Self::default();
        let mut seen = BTreeSet::new();
        for (key, value) in m {
            let key = key.to_scalar_string()?;
            let (remove, key) = key
                .strip_prefix('!')
                .map_or((false, key.as_str()), |k| (true, k));
            let id = Identifier::parse(key)?;
            if !seen.insert(id.as_str().to_owned()) {
                return Err(rich_err("duplicate persistent component"));
            }
            if remove {
                if !known_persistent_key(id.as_str()) {
                    return Err(rich_err("unverified persistent component removal"));
                }
                strict_fields(&value.into_map()?)?;
                out.removed.push(id);
            } else {
                out.values
                    .push(PersistentComponentValue::from_dfu(&id, value, depth + 1)?);
            }
        }
        Ok(out)
    }
}
pub(super) fn known_persistent_key(s: &str) -> bool {
    [
        "minecraft:max_stack_size",
        "minecraft:max_damage",
        "minecraft:damage",
        "minecraft:unbreakable",
        "minecraft:custom_name",
        "minecraft:item_name",
        "minecraft:lore",
        "minecraft:item_model",
        "minecraft:enchantment_glint_override",
        "minecraft:repair_cost",
    ]
    .contains(&s)
}
impl HoverItem {
    fn to_fields(&self, m: &mut DfuFields, depth: usize) -> ProtocolResult<()> {
        if !(1..=99).contains(&self.count)
            || crate::generated::registries::item::by_name(self.item.as_str()).is_none()
        {
            return Err(rich_err("invalid hover item id/count"));
        }
        put_field(m, "id", DfuNbt::string(self.item.as_str()));
        if self.count != 1 {
            put_field(m, "count", DfuNbt::Int(i32::from(self.count)));
        }
        if !self.components.values.is_empty() || !self.components.removed.is_empty() {
            put_field(m, "components", self.components.to_dfu(depth + 1)?);
        }
        Ok(())
    }
    fn from_fields(m: &mut DfuFields, depth: usize) -> ProtocolResult<Self> {
        let item = did(m, "id")?;
        let count = take_field(m, "count")
            .map(DfuNbt::into_int)
            .transpose()?
            .unwrap_or(1);
        if !(1..=99).contains(&count)
            || crate::generated::registries::item::by_name(item.as_str()).is_none()
        {
            return Err(rich_err("invalid hover item id/count"));
        }
        let components = take_field(m, "components")
            .map(|v| PersistentComponentPatch::from_dfu(v, depth + 1))
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            item,
            count: count as u8,
            components,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FilterableComponent {
    pub raw: TextComponent,
    pub filtered: Option<TextComponent>,
}
impl FilterableComponent {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.raw.write(out)?;
        put_opt(out, self.filtered.as_ref(), |w, v| v.write(w))
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            raw: TextComponent::read(r)?,
            filtered: r.read_option(TextComponent::read)?,
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct WrittenBookContent {
    pub title: FilterableString,
    pub author: String,
    pub generation: u8,
    pub pages: Vec<FilterableComponent>,
    pub resolved: bool,
}
impl WrittenBookContent {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        if self.generation > 3 {
            return Err(invalid("book generation", i32::from(self.generation)));
        }
        self.title.write(out, 32)?;
        put_string(out, &self.author, DEFAULT_MAX_STRING_CHARS)?;
        write_varint(i32::from(self.generation), out);
        put_vec(out, &self.pages, MAX_LIST, |w, v| v.write(w))?;
        out.put_u8(u8::from(self.resolved));
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let title = FilterableString::read(r, 32)?;
        let author = r.read_string(DEFAULT_MAX_STRING_CHARS)?;
        let generation = r.read_varint()?;
        if !(0..=3).contains(&generation) {
            return Err(invalid("book generation", generation));
        }
        Ok(Self {
            title,
            author,
            generation: generation as u8,
            pages: read_vec(r, MAX_LIST, FilterableComponent::read)?,
            resolved: r.read_bool()?,
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct TrimMaterial {
    pub palette_id: Identifier,
    pub description: TextComponent,
}
impl TrimMaterial {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.palette_id.write(out)?;
        self.description.write(out)
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            palette_id: r.read_identifier()?,
            description: TextComponent::read(r)?,
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct TrimPattern {
    pub asset_id: Identifier,
    pub description: TextComponent,
    pub decal: bool,
}
impl TrimPattern {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.asset_id.write(out)?;
        self.description.write(out)?;
        out.put_u8(u8::from(self.decal));
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            asset_id: r.read_identifier()?,
            description: TextComponent::read(r)?,
            decal: r.read_bool()?,
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct ArmorTrim {
    pub material: RegistryHolder<TrimMaterial>,
    pub pattern: RegistryHolder<TrimPattern>,
}
impl ArmorTrim {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.material.write_with(out, TrimMaterial::write)?;
        self.pattern.write_with(out, TrimPattern::write)
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            material: RegistryHolder::read_with(r, TrimMaterial::read)?,
            pattern: RegistryHolder::read_with(r, TrimPattern::read)?,
        })
    }
}
/// Instrument.STREAM_CODEC DIRECT_STREAM_CODEC has a fourth field
/// durabilityDamage (VarInt) before the text description. InstrumentComponent
/// maps this holder directly, not an Either<ResourceKey>.
#[derive(Debug, Clone, PartialEq)]
pub struct Instrument {
    pub sound_event: SoundHolder,
    pub use_duration: f32,
    pub range: f32,
    pub durability_damage: i32,
    pub description: TextComponent,
}
impl Instrument {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.sound_event.write(out)?;
        put_float(out, self.use_duration, "instrument use duration")?;
        put_float(out, self.range, "instrument range")?;
        put_nonnegative(out, self.durability_damage, "instrument durability damage")?;
        self.description.write(out)
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            sound_event: SoundHolder::read(r)?,
            use_duration: finite(r.read_f32()?, "instrument use duration")?,
            range: finite(r.read_f32()?, "instrument range")?,
            durability_damage: read_nonnegative(r, "instrument durability damage")?,
            description: TextComponent::read(r)?,
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct JukeboxSong {
    pub sound_event: SoundHolder,
    pub description: TextComponent,
    pub length_in_seconds: f32,
    pub comparator_output: i32,
}
impl JukeboxSong {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        if !(0..=15).contains(&self.comparator_output) {
            return Err(invalid("jukebox comparator output", self.comparator_output));
        }
        self.sound_event.write(out)?;
        self.description.write(out)?;
        put_float(out, self.length_in_seconds, "jukebox song length")?;
        write_varint(self.comparator_output, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let sound_event = SoundHolder::read(r)?;
        let description = TextComponent::read(r)?;
        let length_in_seconds = finite(r.read_f32()?, "jukebox song length")?;
        let comparator_output = r.read_varint()?;
        if !(0..=15).contains(&comparator_output) {
            return Err(invalid("jukebox comparator output", comparator_output));
        }
        Ok(Self {
            sound_event,
            description,
            length_in_seconds,
            comparator_output,
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct PaintingVariant {
    pub width: i32,
    pub height: i32,
    pub asset_id: Identifier,
    pub title: Option<TextComponent>,
    pub author: Option<TextComponent>,
}
impl PaintingVariant {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(positive(self.width, "painting width")?, out);
        write_varint(positive(self.height, "painting height")?, out);
        self.asset_id.write(out)?;
        // Trusted optional Component serializers have the same Boolean +
        // DFU-NBT wire shape; Arrow retains its local bounded parser policy.
        put_opt(out, self.title.as_ref(), |w, v| v.write(w))?;
        put_opt(out, self.author.as_ref(), |w, v| v.write(w))
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            width: positive(r.read_varint()?, "painting width")?,
            height: positive(r.read_varint()?, "painting height")?,
            asset_id: r.read_identifier()?,
            title: r.read_option(TextComponent::read)?,
            author: r.read_option(TextComponent::read)?,
        })
    }
}
/// Fixed 4 unprefixed Components, optional fixed 4 filtered Components,
/// DyeColor idMapper, glowing flag. Optional filtered list is not four
/// independent optionals nor a length-prefixed vector.
#[derive(Debug, Clone, PartialEq)]
pub struct SignText {
    pub messages: [TextComponent; 4],
    pub filtered_messages: Option<[TextComponent; 4]>,
    pub color: DyeColor,
    pub has_glowing_text: bool,
}
impl SignText {
    fn read_four(r: &mut PacketReader<'_>) -> ProtocolResult<[TextComponent; 4]> {
        Ok([
            TextComponent::read(r)?,
            TextComponent::read(r)?,
            TextComponent::read(r)?,
            TextComponent::read(r)?,
        ])
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        for v in &self.messages {
            v.write(out)?;
        }
        put_opt(out, self.filtered_messages.as_ref(), |w, values| {
            for v in values {
                v.write(w)?;
            }
            Ok(())
        })?;
        self.color.write(out)?;
        out.put_u8(u8::from(self.has_glowing_text));
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            messages: Self::read_four(r)?,
            filtered_messages: r.read_option(Self::read_four)?,
            color: DyeColor::read(r)?,
            has_glowing_text: r.read_bool()?,
        })
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum AttributeOperation {
    AddValue = 0,
    AddMultipliedBase = 1,
    AddMultipliedTotal = 2,
}
impl AttributeOperation {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::AddValue),
            1 => Ok(Self::AddMultipliedBase),
            2 => Ok(Self::AddMultipliedTotal),
            n => Err(invalid("attribute operation", n)),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum EquipmentSlotGroup {
    Any = 0,
    MainHand = 1,
    OffHand = 2,
    Hand = 3,
    Feet = 4,
    Legs = 5,
    Chest = 6,
    Head = 7,
    Armor = 8,
    Body = 9,
    Saddle = 10,
}
impl EquipmentSlotGroup {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(*self as i32, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::Any),
            1 => Ok(Self::MainHand),
            2 => Ok(Self::OffHand),
            3 => Ok(Self::Hand),
            4 => Ok(Self::Feet),
            5 => Ok(Self::Legs),
            6 => Ok(Self::Chest),
            7 => Ok(Self::Head),
            8 => Ok(Self::Armor),
            9 => Ok(Self::Body),
            10 => Ok(Self::Saddle),
            n => Err(invalid("equipment slot group", n)),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttributeRef(i32);
impl AttributeRef {
    pub fn new(id: i32) -> ProtocolResult<Self> {
        if !(0..=39).contains(&id) {
            return Err(invalid("attribute registry ID", id));
        }
        Ok(Self(id))
    }
    pub fn id(self) -> i32 {
        self.0
    }
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        write_varint(self.0, out);
        Ok(())
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Self::new(r.read_varint()?)
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct AttributeModifier {
    pub id: Identifier,
    pub amount: f64,
    pub operation: AttributeOperation,
}
impl AttributeModifier {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        if !self.amount.is_finite() {
            return Err(rich_err("nonfinite attribute amount"));
        }
        self.id.write(out)?;
        out.put_f64(self.amount);
        self.operation.write(out)
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let id = r.read_identifier()?;
        let amount = r.read_f64()?;
        if !amount.is_finite() {
            return Err(rich_err("nonfinite attribute amount"));
        }
        Ok(Self {
            id,
            amount,
            operation: AttributeOperation::read(r)?,
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum AttributeDisplay {
    Default,
    Hidden,
    Override(Box<TextComponent>),
}
impl AttributeDisplay {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        match self {
            Self::Default => {
                write_varint(0, out);
                Ok(())
            }
            Self::Hidden => {
                write_varint(1, out);
                Ok(())
            }
            Self::Override(v) => {
                write_varint(2, out);
                v.write(out)
            }
        }
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match r.read_varint()? {
            0 => Ok(Self::Default),
            1 => Ok(Self::Hidden),
            2 => Ok(Self::Override(Box::new(TextComponent::read(r)?))),
            n => Err(invalid("attribute display type", n)),
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct AttributeModifierEntry {
    pub attribute: AttributeRef,
    pub modifier: AttributeModifier,
    pub slot: EquipmentSlotGroup,
    pub display: AttributeDisplay,
}
impl AttributeModifierEntry {
    pub(super) fn write(&self, out: &mut BytesMut) -> ProtocolResult<()> {
        self.attribute.write(out)?;
        self.modifier.write(out)?;
        self.slot.write(out)?;
        self.display.write(out)
    }
    pub(super) fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            attribute: AttributeRef::read(r)?,
            modifier: AttributeModifier::read(r)?,
            slot: EquipmentSlotGroup::read(r)?,
            display: AttributeDisplay::read(r)?,
        })
    }
}
