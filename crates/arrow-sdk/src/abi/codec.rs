#![forbid(unsafe_code)]

//! Frames: a 24-byte `ARW1` header and a payload, all integers little endian.
//!
//! | Offset | Field | Type |
//! |---|---|---|
//! | 0 | magic `ARW1` | `[u8; 4]` |
//! | 4 | ABI major | `u16` |
//! | 6 | ABI minor | `u16` |
//! | 8 | kind | `u8` |
//! | 9 | flags, always 0 | `u8` |
//! | 10 | opcode | `u16` |
//! | 12 | request id | `u32` |
//! | 16 | schema hash | `u32` |
//! | 20 | payload length | `u32` |
//!
//! Every value has exactly one encoding. A decoder accepts that encoding and nothing else, and never
//! panics or allocates more than its input justifies.

use std::fmt;

use super::generated::{
    ABI_MAJOR, ABI_MINOR, HostCommand, HostEvent, HostQuery, HostReply, SCHEMA_HASH, opcode,
};
use crate::data_components::{ComponentCodecError, DataComponentPatch, MAX_COMPONENT_COUNT};
use crate::plugin::EventAction;
use crate::types::{ChatText, Location, PlayerName, PlayerRef};

pub const MAGIC: [u8; 4] = *b"ARW1";
pub const HEADER_LEN: usize = 24;
/// Largest payload of one frame.
pub const MAX_PAYLOAD: usize = 16 * 1024 * 1024;
/// Most commands one callback, or one plugin in one tick, may run.
pub const MAX_COMMANDS: usize = 4096;
/// Bytes of an event reply that are not commands: action, dropped count, command count.
const REPLY_OVERHEAD: usize = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameKind {
    Query = 1,
    Reply = 2,
    Batch = 3,
    Event = 4,
    EventReply = 5,
}

impl FrameKind {
    fn from_wire(byte: u8) -> Option<Self> {
        [
            Self::Query,
            Self::Reply,
            Self::Batch,
            Self::Event,
            Self::EventReply,
        ]
        .into_iter()
        .find(|k| *k as u8 == byte)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// The header or a value ends early.
    Truncated,
    /// Fewer payload bytes than the header declares.
    TruncatedPayload,
    TrailingBytes(usize),
    BadMagic,
    AbiMajor(u16),
    AbiMinor(u16),
    SchemaHash(u32),
    UnknownKind(u8),
    WrongKind(FrameKind),
    UnknownFlags(u8),
    UnknownOpcode(u16),
    WrongOpcode(u16),
    WrongRequestId(u32),
    PayloadTooLarge(u32),
    TooManyCommands(u32),
    TextTooLong(u32),
    NotUtf8,
    NotFinite,
    /// A byte that is not the one encoding of its value.
    NonCanonical(u8),
    InvalidIdentifier,
    OutOfBounds,
    TooManyItems(u32),
    PayloadCapacity(usize),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid ARW1 frame: {self:?}")
    }
}

impl std::error::Error for DecodeError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodeError {
    /// A coordinate or angle is NaN or infinite.
    NotFinite,
    /// The payload would exceed [`MAX_PAYLOAD`].
    PayloadTooLarge(usize),
    InvalidIdentifier,
    OutOfBounds,
    TooManyItems(u32),
    TextTooLong(usize),
    PayloadCapacity(usize),
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFinite => f.write_str("a number is NaN or infinite"),
            Self::PayloadTooLarge(len) => write!(f, "payload of {len} bytes exceeds {MAX_PAYLOAD}"),
            Self::InvalidIdentifier => f.write_str("invalid namespaced identifier"),
            Self::OutOfBounds => f.write_str("value is outside the bounded ABI domain"),
            Self::TooManyItems(count) => write!(f, "item count {count} exceeds the carrier limit"),
            Self::TextTooLong(len) => write!(f, "text of {len} bytes exceeds the carrier limit"),
            Self::PayloadCapacity(len) => write!(
                f,
                "payload of {len} bytes exceeds the bounded carrier capacity"
            ),
        }
    }
}

impl std::error::Error for EncodeError {}

/// A decoded header. `flags` is not kept because only 0 is valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub abi_major: u16,
    pub abi_minor: u16,
    pub kind: FrameKind,
    pub opcode: u16,
    pub request_id: u32,
    /// Compared with [`SCHEMA_HASH`] by the decoders of whole messages.
    pub schema_hash: u32,
    pub payload_len: u32,
}

impl FrameHeader {
    const fn new(kind: FrameKind, opcode: u16, request_id: u32) -> Self {
        let (abi_major, abi_minor, schema_hash) = (ABI_MAJOR, ABI_MINOR, SCHEMA_HASH);
        Self {
            abi_major,
            abi_minor,
            kind,
            opcode,
            request_id,
            schema_hash,
            payload_len: 0,
        }
    }

    /// Splits one complete frame into its header and payload.
    ///
    /// # Errors
    /// The first rule of the format that `frame` breaks.
    pub fn decode(frame: &[u8]) -> Result<(Self, &[u8]), DecodeError> {
        let mut r = FrameReader(frame);
        if r.array()? != MAGIC {
            return Err(DecodeError::BadMagic);
        }
        let abi_major = u16::from_le_bytes(r.array()?);
        if abi_major != ABI_MAJOR {
            return Err(DecodeError::AbiMajor(abi_major));
        }
        let abi_minor = u16::from_le_bytes(r.array()?);
        if abi_minor > ABI_MINOR {
            return Err(DecodeError::AbiMinor(abi_minor));
        }
        let [kind] = r.array()?;
        let kind = FrameKind::from_wire(kind).ok_or(DecodeError::UnknownKind(kind))?;
        let [flags] = r.array()?;
        if flags != 0 {
            return Err(DecodeError::UnknownFlags(flags));
        }
        let opcode = u16::from_le_bytes(r.array()?);
        let request_id = r.u32()?;
        let schema_hash = r.u32()?;
        let payload_len = r.u32()?;
        // A batch holds many operations and has no opcode of its own.
        if !opcode::is_live(opcode) && !(kind == FrameKind::Batch && opcode == 0) {
            return Err(DecodeError::UnknownOpcode(opcode));
        }
        if payload_len as usize > MAX_PAYLOAD {
            return Err(DecodeError::PayloadTooLarge(payload_len));
        }
        let payload = r
            .bytes(payload_len as usize)
            .map_err(|_| DecodeError::TruncatedPayload)?;
        r.end()?;
        Ok((
            Self {
                abi_major,
                abi_minor,
                kind,
                opcode,
                request_id,
                schema_hash,
                payload_len,
            },
            payload,
        ))
    }

    fn expect(frame: &[u8], kind: FrameKind) -> Result<(Self, FrameReader<'_>), DecodeError> {
        let (header, payload) = Self::decode(frame)?;
        if header.schema_hash != SCHEMA_HASH {
            return Err(DecodeError::SchemaHash(header.schema_hash));
        }
        if header.kind != kind {
            return Err(DecodeError::WrongKind(header.kind));
        }
        // Only a query/reply pair has a correlated request ID. Every
        // canonical batch/event/event reply is encoded with zero, so reject
        // aliases that would otherwise silently re-encode with a new ID.
        if matches!(
            kind,
            FrameKind::Batch | FrameKind::Event | FrameKind::EventReply
        ) && header.request_id != 0
        {
            return Err(DecodeError::WrongRequestId(header.request_id));
        }
        Ok((header, FrameReader(payload)))
    }

    fn expect_opcode(&self, opcode: u16) -> Result<(), DecodeError> {
        if self.opcode != opcode {
            return Err(DecodeError::WrongOpcode(self.opcode));
        }
        Ok(())
    }
}

/// One encoded frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameBuffer(Vec<u8>);

impl FrameBuffer {
    fn begin(header: FrameHeader) -> Self {
        let mut out = Vec::with_capacity(64);
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&header.abi_major.to_le_bytes());
        out.extend_from_slice(&header.abi_minor.to_le_bytes());
        out.push(header.kind as u8);
        out.push(0);
        out.extend_from_slice(&header.opcode.to_le_bytes());
        out.extend_from_slice(&header.request_id.to_le_bytes());
        out.extend_from_slice(&header.schema_hash.to_le_bytes());
        out.extend_from_slice(&header.payload_len.to_le_bytes());
        Self(out)
    }

    fn finish(mut self) -> Result<Self, EncodeError> {
        let len = self.0.len() - HEADER_LEN;
        if len > MAX_PAYLOAD {
            return Err(EncodeError::PayloadTooLarge(len));
        }
        self.0[HEADER_LEN - 4..HEADER_LEN].copy_from_slice(&(len as u32).to_le_bytes());
        Ok(self)
    }

    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Unread payload.
pub(crate) struct FrameReader<'a>(&'a [u8]);

impl<'a> FrameReader<'a> {
    fn bytes(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        let (head, tail) = self.0.split_at_checked(len).ok_or(DecodeError::Truncated)?;
        self.0 = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let (head, tail) = self
            .0
            .split_first_chunk::<N>()
            .ok_or(DecodeError::Truncated)?;
        self.0 = tail;
        Ok(*head)
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        self.array().map(u32::from_le_bytes)
    }

    fn text(&mut self, max: usize) -> Result<&'a str, DecodeError> {
        let len = self.u32()?;
        if len as usize > max {
            return Err(DecodeError::TextTooLong(len));
        }
        std::str::from_utf8(self.bytes(len as usize)?).map_err(|_| DecodeError::NotUtf8)
    }

    fn end(&self) -> Result<(), DecodeError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::TrailingBytes(self.0.len()))
        }
    }
}

/// The encoding of one schema type.
pub(crate) trait Wire: Sized {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError>;
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError>;
}

impl Wire for bool {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        out.0.push(u8::from(*self));
        Ok(())
    }

    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        match input.array()? {
            [0] => Ok(false),
            [1] => Ok(true),
            [other] => Err(DecodeError::NonCanonical(other)),
        }
    }
}

impl Wire for u64 {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        out.0.extend_from_slice(&self.to_le_bytes());
        Ok(())
    }

    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        input.array().map(Self::from_le_bytes)
    }
}

macro_rules! finite_float {
    ($float:ty) => {
        impl Wire for $float {
            fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
                if !self.is_finite() {
                    return Err(EncodeError::NotFinite);
                }
                out.0.extend_from_slice(&self.to_le_bytes());
                Ok(())
            }

            fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
                let value = Self::from_le_bytes(input.array()?);
                if value.is_finite() {
                    Ok(value)
                } else {
                    Err(DecodeError::NotFinite)
                }
            }
        }
    };
}

finite_float!(f64);
finite_float!(f32);

impl Wire for [u8; 16] {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        out.0.extend_from_slice(self);
        Ok(())
    }

    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        input.array()
    }
}

impl Wire for PlayerRef {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        self.uuid().put(out)?;
        self.generation().put(out)
    }

    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        Ok(Self::new(Wire::take(input)?, Wire::take(input)?))
    }
}

impl Wire for Location {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        self.x.put(out)?;
        self.y.put(out)?;
        self.z.put(out)?;
        self.yaw.put(out)?;
        self.pitch.put(out)
    }

    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            x: Wire::take(input)?,
            y: Wire::take(input)?,
            z: Wire::take(input)?,
            yaw: Wire::take(input)?,
            pitch: Wire::take(input)?,
        })
    }
}

macro_rules! text_wire {
    ($text:ident) => {
        impl Wire for $text {
            fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
                out.u32(self.as_str().len() as u32);
                out.0.extend_from_slice(self.as_str().as_bytes());
                Ok(())
            }

            fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
                let text = input.text(Self::MAX_BYTES)?;
                Self::new(text).map_err(|e| DecodeError::TextTooLong(e.bytes as u32))
            }
        }
    };
}

text_wire!(ChatText);
text_wire!(PlayerName);

impl<T: Wire> Wire for Option<T> {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        self.is_some().put(out)?;
        self.as_ref().map_or(Ok(()), |value| value.put(out))
    }

    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        if bool::take(input)? {
            T::take(input).map(Some)
        } else {
            Ok(None)
        }
    }
}

// Extended bounded SDK v2 carriers. These codecs are not opcodes; binding
// them to the generated ABI requires an independently approved schema change.
impl Wire for u8 {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        out.0.push(*self);
        Ok(())
    }
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        let [value] = input.array()?;
        Ok(value)
    }
}

impl Wire for u16 {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        out.0.extend_from_slice(&self.to_le_bytes());
        Ok(())
    }
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        input.array().map(Self::from_le_bytes)
    }
}

impl Wire for u32 {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        out.0.extend_from_slice(&self.to_le_bytes());
        Ok(())
    }
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        input.array().map(Self::from_le_bytes)
    }
}

impl Wire for i32 {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        out.0.extend_from_slice(&self.to_le_bytes());
        Ok(())
    }
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        input.array().map(Self::from_le_bytes)
    }
}

impl Wire for i64 {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        out.0.extend_from_slice(&self.to_le_bytes());
        Ok(())
    }
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        input.array().map(Self::from_le_bytes)
    }
}

/// An entity identity and its incarnation. A nonzero generation is required
/// on the wire; the host still resolves the exact live identity at commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityRef {
    id: i32,
    generation: u64,
}

impl EntityRef {
    pub fn new(id: i32, generation: u64) -> Result<Self, EncodeError> {
        if generation == 0 {
            return Err(EncodeError::OutOfBounds);
        }
        Ok(Self { id, generation })
    }

    #[must_use]
    pub const fn id(&self) -> i32 {
        self.id
    }

    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }
}

impl Wire for EntityRef {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        if self.generation == 0 {
            return Err(EncodeError::OutOfBounds);
        }
        self.id.put(out)?;
        self.generation.put(out)
    }
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        let id = i32::take(input)?;
        let generation = u64::take(input)?;
        Self::new(id, generation).map_err(|_| DecodeError::OutOfBounds)
    }
}

/// An ABI world identity and generation, not evidence of world existence.
/// World ID zero is legal; the connection's host verifies generation/scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorldRef {
    id: u32,
    generation: u64,
}

impl WorldRef {
    pub fn new(id: u32, generation: u64) -> Result<Self, EncodeError> {
        if generation == 0 {
            return Err(EncodeError::OutOfBounds);
        }
        Ok(Self { id, generation })
    }

    #[must_use]
    pub const fn id(&self) -> u32 {
        self.id
    }

    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }
}

impl Wire for WorldRef {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        if self.generation == 0 {
            return Err(EncodeError::OutOfBounds);
        }
        self.id.put(out)?;
        self.generation.put(out)
    }
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        let id = u32::take(input)?;
        let generation = u64::take(input)?;
        Self::new(id, generation).map_err(|_| DecodeError::OutOfBounds)
    }
}

/// Wire-level block-coordinate envelope. Actual dimension height, border
/// and chunk availability are narrower native world facts, not codec facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockCoord {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}
impl BlockCoord {
    pub const MAX_HORIZONTAL: i32 = 30_000_000;
    pub const MIN_Y: i32 = -2048;
    pub const MAX_Y: i32 = 2048;

    pub fn new(x: i32, y: i32, z: i32) -> Result<Self, EncodeError> {
        let value = Self { x, y, z };
        value.validate()?;
        Ok(value)
    }

    fn validate(&self) -> Result<(), EncodeError> {
        if !(-Self::MAX_HORIZONTAL..=Self::MAX_HORIZONTAL).contains(&self.x)
            || !(-Self::MAX_HORIZONTAL..=Self::MAX_HORIZONTAL).contains(&self.z)
            || !(Self::MIN_Y..=Self::MAX_Y).contains(&self.y)
        {
            return Err(EncodeError::OutOfBounds);
        }
        Ok(())
    }
}
impl Wire for BlockCoord {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        self.validate()?;
        self.x.put(out)?;
        self.y.put(out)?;
        self.z.put(out)
    }
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        let x = i32::take(input)?;
        let y = i32::take(input)?;
        let z = i32::take(input)?;
        Self::new(x, y, z).map_err(|_| DecodeError::OutOfBounds)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkCoord {
    pub x: i32,
    pub z: i32,
}
impl ChunkCoord {
    pub const MAX_HORIZONTAL: i32 = 1_875_000;

    pub fn new(x: i32, z: i32) -> Result<Self, EncodeError> {
        let value = Self { x, z };
        value.validate()?;
        Ok(value)
    }
    fn validate(&self) -> Result<(), EncodeError> {
        if !(-Self::MAX_HORIZONTAL..=Self::MAX_HORIZONTAL).contains(&self.x)
            || !(-Self::MAX_HORIZONTAL..=Self::MAX_HORIZONTAL).contains(&self.z)
        {
            return Err(EncodeError::OutOfBounds);
        }
        Ok(())
    }
}
impl Wire for ChunkCoord {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        self.validate()?;
        self.x.put(out)?;
        self.z.put(out)
    }
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        let x = i32::take(input)?;
        let z = i32::take(input)?;
        Self::new(x, z).map_err(|_| DecodeError::OutOfBounds)
    }
}

/// A finite vector. This carrier imposes no world-specific movement policy.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec3F64 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}
impl Vec3F64 {
    pub fn new(x: f64, y: f64, z: f64) -> Result<Self, EncodeError> {
        let value = Self { x, y, z };
        value.validate()?;
        Ok(value)
    }
    fn validate(&self) -> Result<(), EncodeError> {
        if !self.x.is_finite() || !self.y.is_finite() || !self.z.is_finite() {
            return Err(EncodeError::NotFinite);
        }
        Ok(())
    }
}
impl Wire for Vec3F64 {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        self.validate()?;
        self.x.put(out)?;
        self.y.put(out)?;
        self.z.put(out)
    }
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            x: f64::take(input)?,
            y: f64::take(input)?,
            z: f64::take(input)?,
        })
    }
}

/// A logical resource identifier, never a filesystem path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct NamespacedId(String);
impl NamespacedId {
    pub const MAX_BYTES: usize = 128;

    pub fn new(text: impl AsRef<str>) -> Result<Self, EncodeError> {
        let text = text.as_ref();
        if !Self::valid(text) {
            return Err(EncodeError::InvalidIdentifier);
        }
        Ok(Self(text.to_owned()))
    }

    fn valid(text: &str) -> bool {
        if text.len() > Self::MAX_BYTES {
            return false;
        }
        let Some((namespace, path)) = text.split_once(':') else {
            return false;
        };
        let namespace_byte =
            |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-');
        !namespace.is_empty()
            && !path.is_empty()
            && namespace.bytes().all(namespace_byte)
            && path.bytes().all(|b| namespace_byte(b) || b == b'/')
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl Wire for NamespacedId {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        if !Self::valid(self.as_str()) {
            return Err(EncodeError::InvalidIdentifier);
        }
        out.u32(self.as_str().len() as u32);
        out.0.extend_from_slice(self.as_str().as_bytes());
        Ok(())
    }
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        let text = input.text(Self::MAX_BYTES)?;
        Self::new(text).map_err(|_| DecodeError::InvalidIdentifier)
    }
}

/// Bounded UTF-8 text; length is bytes, not Unicode scalar count.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct ShortText(String);
impl ShortText {
    pub const MAX_BYTES: usize = 256;

    pub fn new(text: impl AsRef<str>) -> Result<Self, EncodeError> {
        let text = text.as_ref();
        if text.len() > Self::MAX_BYTES {
            return Err(EncodeError::TextTooLong(text.len()));
        }
        Ok(Self(text.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl Wire for ShortText {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        if self.0.len() > Self::MAX_BYTES {
            return Err(EncodeError::TextTooLong(self.0.len()));
        }
        out.u32(self.0.len() as u32);
        out.0.extend_from_slice(self.0.as_bytes());
        Ok(())
    }
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        let text = input.text(Self::MAX_BYTES)?;
        // FrameReader already checked UTF-8 and the exact byte length.
        Ok(Self(text.to_owned()))
    }
}

const MAX_LIST_ITEMS: usize = 64;

fn list_len(count: usize) -> Result<u32, EncodeError> {
    if count > MAX_LIST_ITEMS {
        return Err(EncodeError::TooManyItems(
            u32::try_from(count).unwrap_or(u32::MAX),
        ));
    }
    Ok(count as u32)
}

fn take_list_len(input: &mut FrameReader<'_>) -> Result<u32, DecodeError> {
    let count = input.u32()?;
    if count > MAX_LIST_ITEMS as u32 {
        return Err(DecodeError::TooManyItems(count));
    }
    // Every entry has at least a four-byte string length. Do not even start
    // allocating items from a count that the remaining input cannot hold.
    if input.0.len() < count as usize * 4 {
        return Err(DecodeError::Truncated);
    }
    Ok(count)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagList(Vec<NamespacedId>);
impl TagList {
    pub const MAX_ITEMS: usize = MAX_LIST_ITEMS;

    pub fn new(items: Vec<NamespacedId>) -> Result<Self, EncodeError> {
        list_len(items.len())?;
        Ok(Self(items.into_boxed_slice().into_vec()))
    }

    #[must_use]
    pub fn as_slice(&self) -> &[NamespacedId] {
        &self.0
    }
}
impl Wire for TagList {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        let count = list_len(self.0.len())?;
        count.put(out)?;
        self.0.iter().try_for_each(|item| item.put(out))
    }
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        let count = take_list_len(input)?;
        let mut items = Vec::new();
        for _ in 0..count {
            items.push(NamespacedId::take(input)?);
        }
        Ok(Self(items))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextList(Vec<ShortText>);
impl TextList {
    pub const MAX_ITEMS: usize = MAX_LIST_ITEMS;

    pub fn new(items: Vec<ShortText>) -> Result<Self, EncodeError> {
        list_len(items.len())?;
        Ok(Self(items.into_boxed_slice().into_vec()))
    }

    #[must_use]
    pub fn as_slice(&self) -> &[ShortText] {
        &self.0
    }
}
impl Wire for TextList {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        let count = list_len(self.0.len())?;
        count.put(out)?;
        self.0.iter().try_for_each(|item| item.put(out))
    }
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        let count = take_list_len(input)?;
        let mut items = Vec::new();
        for _ in 0..count {
            items.push(ShortText::take(input)?);
        }
        Ok(Self(items))
    }
}

/// Item-stack scalar specification, not a complete native item prototype or
/// DataComponentPatch. A count of zero is represented explicitly in this DTO.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemStackSpec {
    pub item_id: NamespacedId,
    pub count: u8,
    pub damage: u32,
    pub custom_name: Option<ShortText>,
    pub component_count: u16,
}
impl ItemStackSpec {
    fn validate(&self) -> Result<(), EncodeError> {
        if self.count > 99 {
            return Err(EncodeError::OutOfBounds);
        }
        if usize::from(self.component_count) > crate::data_components::DATA_COMPONENT_COUNT {
            return Err(EncodeError::TooManyItems(u32::from(self.component_count)));
        }
        Ok(())
    }
}
impl Wire for ItemStackSpec {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        self.validate()?;
        self.item_id.put(out)?;
        self.count.put(out)?;
        self.damage.put(out)?;
        self.custom_name.put(out)?;
        self.component_count.put(out)
    }
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        let item_id = NamespacedId::take(input)?;
        let count = u8::take(input)?;
        if count > 99 {
            return Err(DecodeError::OutOfBounds);
        }
        let damage = u32::take(input)?;
        let custom_name = <Option<ShortText> as Wire>::take(input)?;
        let component_count = u16::take(input)?;
        if usize::from(component_count) > crate::data_components::DATA_COMPONENT_COUNT {
            return Err(DecodeError::TooManyItems(u32::from(component_count)));
        }
        Ok(Self {
            item_id,
            count,
            damage,
            custom_name,
            component_count,
        })
    }
}

/// Bounded scalar/text projection of a component entry. The ID domain is the
/// actual SDK registry's 122 identifiers. This format does NOT implement the
/// individual component semantics or their native Minecraft wire codecs.
#[derive(Debug, Clone, PartialEq)]
pub struct ComponentEntrySpec {
    pub component_id: u16,
    pub present: bool,
    pub int_value: i64,
    pub float_value: f32,
    pub flag: bool,
    pub text_value: Option<ShortText>,
}
impl ComponentEntrySpec {
    fn validate(&self) -> Result<(), EncodeError> {
        if usize::from(self.component_id) >= crate::data_components::DATA_COMPONENT_COUNT {
            return Err(EncodeError::OutOfBounds);
        }
        if !self.float_value.is_finite() {
            return Err(EncodeError::NotFinite);
        }
        Ok(())
    }
}
impl Wire for ComponentEntrySpec {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        self.validate()?;
        self.component_id.put(out)?;
        self.present.put(out)?;
        self.int_value.put(out)?;
        self.float_value.put(out)?;
        self.flag.put(out)?;
        self.text_value.put(out)
    }
    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        let component_id = u16::take(input)?;
        if usize::from(component_id) >= crate::data_components::DATA_COMPONENT_COUNT {
            return Err(DecodeError::OutOfBounds);
        }
        Ok(Self {
            component_id,
            present: bool::take(input)?,
            int_value: i64::take(input)?,
            float_value: f32::take(input)?,
            flag: bool::take(input)?,
            text_value: <Option<ShortText> as Wire>::take(input)?,
        })
    }
}

/// Maximum serialized byte length of a [`DataComponentPatch`] carried inside one ABI frame.
pub const MAX_DATA_COMPONENT_PATCH_WIRE_BYTES: usize = 65_536;

impl Wire for DataComponentPatch {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        let bytes = self.encode_patch().map_err(|err| match err {
            ComponentCodecError::NonFiniteFloat => EncodeError::NotFinite,
            ComponentCodecError::InvalidIdentifier => EncodeError::InvalidIdentifier,
            ComponentCodecError::OversizedCount => {
                EncodeError::TooManyItems(MAX_COMPONENT_COUNT as u32 + 1)
            }
            ComponentCodecError::OversizedPatch | ComponentCodecError::OversizedBlob => {
                EncodeError::PayloadCapacity(MAX_DATA_COMPONENT_PATCH_WIRE_BYTES + 1)
            }
            ComponentCodecError::BadMagic
            | ComponentCodecError::Truncated
            | ComponentCodecError::TrailingBytes
            | ComponentCodecError::UnknownId(_)
            | ComponentCodecError::UnknownTag(_)
            | ComponentCodecError::UnknownOperation(_)
            | ComponentCodecError::DuplicateId(_)
            | ComponentCodecError::ConflictingId(_)
            | ComponentCodecError::DuplicateEnchantment
            | ComponentCodecError::NonCanonicalOrder
            | ComponentCodecError::WrongValueKind { .. }
            | ComponentCodecError::InvalidBoolean(_)
            | ComponentCodecError::InvalidColor(_)
            | ComponentCodecError::InvalidUtf8
            | ComponentCodecError::InvalidSlotGroup
            | ComponentCodecError::InvalidValue(_)
            | ComponentCodecError::NestingLimit => EncodeError::OutOfBounds,
        })?;
        if bytes.len() > MAX_DATA_COMPONENT_PATCH_WIRE_BYTES {
            return Err(EncodeError::PayloadCapacity(bytes.len()));
        }
        out.u32(bytes.len() as u32);
        out.0.extend_from_slice(&bytes);
        Ok(())
    }

    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        let len = input.u32()? as usize;
        if len > MAX_DATA_COMPONENT_PATCH_WIRE_BYTES {
            return Err(DecodeError::PayloadCapacity(len));
        }
        let bytes = input.bytes(len)?;
        Self::decode_patch(bytes).map_err(|err| match err {
            ComponentCodecError::BadMagic => DecodeError::BadMagic,
            ComponentCodecError::Truncated => DecodeError::Truncated,
            ComponentCodecError::TrailingBytes => DecodeError::TrailingBytes(1),
            ComponentCodecError::OversizedPatch | ComponentCodecError::OversizedBlob => {
                DecodeError::PayloadCapacity(len)
            }
            ComponentCodecError::OversizedCount => {
                DecodeError::TooManyItems(MAX_COMPONENT_COUNT as u32 + 1)
            }
            ComponentCodecError::InvalidBoolean(b) => DecodeError::NonCanonical(b),
            ComponentCodecError::UnknownTag(t) => DecodeError::NonCanonical(t),
            ComponentCodecError::UnknownOperation(o) => DecodeError::NonCanonical(o),
            ComponentCodecError::NonFiniteFloat => DecodeError::NotFinite,
            ComponentCodecError::InvalidUtf8 => DecodeError::NotUtf8,
            ComponentCodecError::InvalidIdentifier => DecodeError::InvalidIdentifier,
            ComponentCodecError::UnknownId(_)
            | ComponentCodecError::DuplicateId(_)
            | ComponentCodecError::ConflictingId(_)
            | ComponentCodecError::DuplicateEnchantment
            | ComponentCodecError::NonCanonicalOrder
            | ComponentCodecError::WrongValueKind { .. }
            | ComponentCodecError::InvalidColor(_)
            | ComponentCodecError::InvalidSlotGroup
            | ComponentCodecError::InvalidValue(_)
            | ComponentCodecError::NestingLimit => DecodeError::OutOfBounds,
        })
    }
}

/// Bounded uninterpreted byte payload (Blueprint §2.3).
///
/// Allowed only on the six explicitly allowlisted ABI carriers (`SendPluginMessage`,
/// `PluginMessageReceived`, `CallService`, `ServiceCalled`, `KvPut`, `KvGet`).
/// No host-side payload parsing is performed; length is checked before allocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpaqueBytes(Vec<u8>);

impl OpaqueBytes {
    /// Maximum payload size in bytes for one bounded opaque carrier.
    pub const MAX_BYTES: usize = 65_536;

    /// Wraps `bytes` after checking the [`Self::MAX_BYTES`] cap.
    ///
    /// # Errors
    /// [`EncodeError::PayloadCapacity`] when `bytes.len() > Self::MAX_BYTES`.
    pub fn new(bytes: Vec<u8>) -> Result<Self, EncodeError> {
        if bytes.len() > Self::MAX_BYTES {
            return Err(EncodeError::PayloadCapacity(bytes.len()));
        }
        Ok(Self(bytes.into_boxed_slice().into_vec()))
    }

    /// Copies `bytes` after checking [`Self::MAX_BYTES`] before allocating.
    ///
    /// # Errors
    /// [`EncodeError::PayloadCapacity`] when `bytes.len() > Self::MAX_BYTES`.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, EncodeError> {
        if bytes.len() > Self::MAX_BYTES {
            return Err(EncodeError::PayloadCapacity(bytes.len()));
        }
        Ok(Self(bytes.to_vec()))
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

impl Wire for OpaqueBytes {
    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        if self.0.len() > Self::MAX_BYTES {
            return Err(EncodeError::PayloadCapacity(self.0.len()));
        }
        out.u32(self.0.len() as u32);
        out.0.extend_from_slice(&self.0);
        Ok(())
    }

    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        let len = input.u32()? as usize;
        if len > Self::MAX_BYTES {
            return Err(DecodeError::PayloadCapacity(len));
        }
        let bytes = input.bytes(len)?;
        Ok(Self(bytes.to_vec()))
    }
}

/// Commands queued by one callback, in order.
///
/// Commands past [`MAX_COMMANDS`] or [`MAX_PAYLOAD`] are not kept, only counted, and the host reports
/// them as `BudgetExceeded`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HostCommandBatch {
    commands: Vec<HostCommand>,
    bytes: usize,
    dropped: u32,
}

impl HostCommandBatch {
    /// # Errors
    /// [`EncodeError::NotFinite`]; the batch is unchanged then.
    pub fn push(&mut self, command: HostCommand) -> Result<(), EncodeError> {
        let bytes = self
            .bytes
            .checked_add(command_len(&command)?)
            .ok_or(EncodeError::PayloadTooLarge(usize::MAX))?;
        // Once one command is dropped every later one is too, so what runs is always a prefix.
        if self.dropped > 0
            || self.commands.len() == MAX_COMMANDS
            || bytes > MAX_PAYLOAD - REPLY_OVERHEAD
        {
            self.dropped = self.dropped.saturating_add(1);
        } else {
            self.bytes = bytes;
            self.commands.push(command);
        }
        Ok(())
    }

    #[must_use]
    pub fn commands(&self) -> &[HostCommand] {
        &self.commands
    }

    #[must_use]
    pub fn into_commands(self) -> Vec<HostCommand> {
        self.commands
    }

    /// Commands that did not fit.
    #[must_use]
    pub const fn dropped(&self) -> u32 {
        self.dropped
    }

    pub(crate) fn pending_teleport(&self, player: PlayerRef) -> Option<Location> {
        self.commands
            .iter()
            .rev()
            .find_map(|command| match command {
                HostCommand::Teleport(t) => (t.player == player).then_some(t.to),
                _ => None,
            })
    }

    fn put_command(command: &HostCommand, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        out.0.extend_from_slice(&command.opcode().to_le_bytes());
        let at = out.0.len();
        out.u32(0);
        command.put_body(out)?;
        let body_len = out.0.len() - at - 4;
        let len = u32::try_from(body_len).map_err(|_| EncodeError::PayloadTooLarge(body_len))?;
        out.0[at..at + 4].copy_from_slice(&len.to_le_bytes());
        Ok(())
    }

    fn put(&self, out: &mut FrameBuffer) -> Result<(), EncodeError> {
        out.u32(self.dropped);
        out.u32(self.commands.len() as u32);
        self.commands
            .iter()
            .try_for_each(|command| Self::put_command(command, out))
    }

    fn take(input: &mut FrameReader<'_>) -> Result<Self, DecodeError> {
        let dropped = input.u32()?;
        let count = input.u32()?;
        if count as usize > MAX_COMMANDS {
            return Err(DecodeError::TooManyCommands(count));
        }
        // Each command necessarily has a two-byte opcode and four-byte
        // body length. Reject an impossible advertised count immediately.
        if count as usize > input.0.len() / 6 {
            return Err(DecodeError::Truncated);
        }
        let before = input.0.len();
        let mut commands = Vec::new();
        for _ in 0..count {
            let opcode = u16::from_le_bytes(input.array()?);
            let len = input.u32()?;
            let mut body = FrameReader(input.bytes(len as usize)?);
            commands.push(HostCommand::take_body(opcode, &mut body)?);
            body.end()?;
        }
        Ok(Self {
            commands,
            bytes: before - input.0.len(),
            dropped,
        })
    }
}

/// Bytes `command` takes inside a batch, which is what byte budgets count.
///
/// # Errors
/// [`EncodeError::NotFinite`].
pub fn command_len(command: &HostCommand) -> Result<usize, EncodeError> {
    let mut out = FrameBuffer(Vec::new());
    HostCommandBatch::put_command(command, &mut out)?;
    Ok(out.0.len())
}

/// What a plugin answers to an event.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EventReply {
    pub action: EventAction,
    pub batch: HostCommandBatch,
}

/// # Errors
/// Never for a query built from valid parts.
pub fn encode_query(query: &HostQuery, request_id: u32) -> Result<FrameBuffer, EncodeError> {
    let mut out = FrameBuffer::begin(FrameHeader::new(
        FrameKind::Query,
        query.opcode(),
        request_id,
    ));
    query.put_body(&mut out)?;
    out.finish()
}

/// # Errors
/// [`DecodeError`] unless `frame` is exactly one valid query frame.
pub fn decode_query(frame: &[u8]) -> Result<(u32, HostQuery), DecodeError> {
    let (header, mut body) = FrameHeader::expect(frame, FrameKind::Query)?;
    let query = HostQuery::take_body(header.opcode, &mut body)?;
    body.end()?;
    Ok((header.request_id, query))
}

/// # Errors
/// [`EncodeError::NotFinite`] when the host holds a non-finite position.
pub fn encode_reply(reply: &HostReply, request_id: u32) -> Result<FrameBuffer, EncodeError> {
    let mut out = FrameBuffer::begin(FrameHeader::new(
        FrameKind::Reply,
        reply.opcode(),
        request_id,
    ));
    reply.put_body(&mut out)?;
    out.finish()
}

/// Decodes the answer to the query `opcode` that was sent with `request_id`.
///
/// # Errors
/// [`DecodeError`] unless `frame` is exactly one valid reply to that query.
pub fn decode_reply(frame: &[u8], opcode: u16, request_id: u32) -> Result<HostReply, DecodeError> {
    let (header, mut body) = FrameHeader::expect(frame, FrameKind::Reply)?;
    header.expect_opcode(opcode)?;
    if header.request_id != request_id {
        return Err(DecodeError::WrongRequestId(header.request_id));
    }
    let reply = HostReply::take_body(header.opcode, &mut body)?;
    body.end()?;
    Ok(reply)
}

/// # Errors
/// [`EncodeError::NotFinite`] when the event carries a non-finite position.
pub fn encode_event(event: &HostEvent) -> Result<FrameBuffer, EncodeError> {
    let mut out = FrameBuffer::begin(FrameHeader::new(FrameKind::Event, event.opcode(), 0));
    event.put_body(&mut out)?;
    out.finish()
}

/// # Errors
/// [`DecodeError`] unless `frame` is exactly one valid event frame.
pub fn decode_event(frame: &[u8]) -> Result<HostEvent, DecodeError> {
    let (header, mut body) = FrameHeader::expect(frame, FrameKind::Event)?;
    let event = HostEvent::take_body(header.opcode, &mut body)?;
    body.end()?;
    Ok(event)
}

/// # Errors
/// Never for a batch built with [`HostCommandBatch::push`].
pub fn encode_batch(batch: &HostCommandBatch) -> Result<FrameBuffer, EncodeError> {
    let mut out = FrameBuffer::begin(FrameHeader::new(FrameKind::Batch, 0, 0));
    batch.put(&mut out)?;
    out.finish()
}

/// # Errors
/// [`DecodeError`] unless `frame` is exactly one valid batch frame.
pub fn decode_batch(frame: &[u8]) -> Result<HostCommandBatch, DecodeError> {
    let (header, mut body) = FrameHeader::expect(frame, FrameKind::Batch)?;
    header.expect_opcode(0)?;
    let batch = HostCommandBatch::take(&mut body)?;
    body.end()?;
    Ok(batch)
}

/// Encodes the answer to the event `opcode`.
///
/// # Errors
/// Never for a batch built with [`HostCommandBatch::push`].
pub fn encode_event_reply(reply: &EventReply, opcode: u16) -> Result<FrameBuffer, EncodeError> {
    if !opcode::is_live(opcode) {
        return Err(EncodeError::OutOfBounds);
    }
    let mut out = FrameBuffer::begin(FrameHeader::new(FrameKind::EventReply, opcode, 0));
    (reply.action == EventAction::Cancel).put(&mut out)?;
    reply.batch.put(&mut out)?;
    out.finish()
}

/// Decodes the answer to the event `opcode`.
///
/// # Errors
/// [`DecodeError`] unless `frame` is exactly one valid reply to that event.
pub fn decode_event_reply(frame: &[u8], opcode: u16) -> Result<EventReply, DecodeError> {
    let (header, mut body) = FrameHeader::expect(frame, FrameKind::EventReply)?;
    header.expect_opcode(opcode)?;
    let action = if bool::take(&mut body)? {
        EventAction::Cancel
    } else {
        EventAction::Continue
    };
    let batch = HostCommandBatch::take(&mut body)?;
    body.end()?;
    Ok(EventReply { action, batch })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_components::DATA_COMPONENT_COUNT;

    fn encode_wire<T: Wire>(value: &T) -> Result<Vec<u8>, EncodeError> {
        let mut buf = FrameBuffer(Vec::new());
        value.put(&mut buf)?;
        Ok(buf.0)
    }

    fn decode_wire<T: Wire>(bytes: &[u8]) -> Result<T, DecodeError> {
        let mut reader = FrameReader(bytes);
        let value = T::take(&mut reader)?;
        reader.end()?;
        Ok(value)
    }

    #[test]
    fn le_primitives_round_trip_and_reject_truncation() {
        for v in [0u8, 1, 0x7f, u8::MAX] {
            let wire = encode_wire(&v).expect("u8 encodes");
            assert_eq!(wire, [v]);
            assert_eq!(decode_wire::<u8>(&wire), Ok(v));
        }
        assert_eq!(decode_wire::<u8>(&[]), Err(DecodeError::Truncated));

        for v in [0u16, 0x1234, u16::MAX] {
            let wire = encode_wire(&v).expect("u16 encodes");
            assert_eq!(wire, v.to_le_bytes());
            assert_eq!(decode_wire::<u16>(&wire), Ok(v));
        }
        assert_eq!(decode_wire::<u16>(&[0x34]), Err(DecodeError::Truncated));

        for v in [0u32, 0x1234_5678, u32::MAX] {
            let wire = encode_wire(&v).expect("u32 encodes");
            assert_eq!(wire, v.to_le_bytes());
            assert_eq!(decode_wire::<u32>(&wire), Ok(v));
        }
        assert_eq!(decode_wire::<u32>(&[1, 2, 3]), Err(DecodeError::Truncated));

        for v in [i32::MIN, -1, 0, 42, i32::MAX] {
            let wire = encode_wire(&v).expect("i32 encodes");
            assert_eq!(wire, v.to_le_bytes());
            assert_eq!(decode_wire::<i32>(&wire), Ok(v));
        }
        assert_eq!(
            decode_wire::<i32>(&[0xff, 0xff, 0xff]),
            Err(DecodeError::Truncated)
        );

        for v in [i64::MIN, -1, 0, 0x0102_0304_0506_0708, i64::MAX] {
            let wire = encode_wire(&v).expect("i64 encodes");
            assert_eq!(wire, v.to_le_bytes());
            assert_eq!(decode_wire::<i64>(&wire), Ok(v));
        }
        assert_eq!(decode_wire::<i64>(&[0; 7]), Err(DecodeError::Truncated));
        assert_eq!(
            decode_wire::<u16>(&[1, 2, 3]),
            Err(DecodeError::TrailingBytes(1))
        );
    }

    #[test]
    fn entity_ref_and_world_ref_round_trip_and_reject_zero_generation() {
        for (id, generation) in [(i32::MIN, 1u64), (0, 9), (42, u64::MAX)] {
            let r = EntityRef::new(id, generation).expect("valid entity ref");
            assert_eq!((r.id(), r.generation()), (id, generation));
            let wire = encode_wire(&r).expect("encode entity ref");
            assert_eq!(wire.len(), 12);
            assert_eq!(&wire[..4], &id.to_le_bytes());
            assert_eq!(&wire[4..], &generation.to_le_bytes());
            assert_eq!(decode_wire::<EntityRef>(&wire), Ok(r));
        }
        assert_eq!(EntityRef::new(7, 0), Err(EncodeError::OutOfBounds));
        assert_eq!(
            encode_wire(&EntityRef {
                id: 7,
                generation: 0
            }),
            Err(EncodeError::OutOfBounds)
        );
        let mut bad_entity = 7i32.to_le_bytes().to_vec();
        bad_entity.extend_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            decode_wire::<EntityRef>(&bad_entity),
            Err(DecodeError::OutOfBounds)
        );
        assert_eq!(
            decode_wire::<EntityRef>(&bad_entity[..11]),
            Err(DecodeError::Truncated)
        );

        for (id, generation) in [(0u32, 1u64), (17, 5), (u32::MAX, u64::MAX)] {
            let r = WorldRef::new(id, generation).expect("valid world ref");
            assert_eq!((r.id(), r.generation()), (id, generation));
            let wire = encode_wire(&r).expect("encode world ref");
            assert_eq!(wire.len(), 12);
            assert_eq!(&wire[..4], &id.to_le_bytes());
            assert_eq!(&wire[4..], &generation.to_le_bytes());
            assert_eq!(decode_wire::<WorldRef>(&wire), Ok(r));
        }
        assert_eq!(WorldRef::new(0, 0), Err(EncodeError::OutOfBounds));
        assert_eq!(
            encode_wire(&WorldRef {
                id: 0,
                generation: 0
            }),
            Err(EncodeError::OutOfBounds)
        );
        let mut bad_world = 0u32.to_le_bytes().to_vec();
        bad_world.extend_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            decode_wire::<WorldRef>(&bad_world),
            Err(DecodeError::OutOfBounds)
        );
        assert_eq!(
            decode_wire::<WorldRef>(&bad_world[..11]),
            Err(DecodeError::Truncated)
        );
    }

    #[test]
    fn block_coord_and_chunk_coord_bounds_are_enforced_symmetrically() {
        let valid_blocks = [
            (0, 0, 0),
            (
                -BlockCoord::MAX_HORIZONTAL,
                BlockCoord::MIN_Y,
                -BlockCoord::MAX_HORIZONTAL,
            ),
            (
                BlockCoord::MAX_HORIZONTAL,
                BlockCoord::MAX_Y,
                BlockCoord::MAX_HORIZONTAL,
            ),
        ];
        for (x, y, z) in valid_blocks {
            let c = BlockCoord::new(x, y, z).expect("in-bounds block coord");
            let wire = encode_wire(&c).expect("encode block coord");
            assert_eq!(wire.len(), 12);
            assert_eq!(decode_wire::<BlockCoord>(&wire), Ok(c));
        }
        let invalid_blocks = [
            (BlockCoord::MAX_HORIZONTAL + 1, 0, 0),
            (-BlockCoord::MAX_HORIZONTAL - 1, 0, 0),
            (0, BlockCoord::MAX_Y + 1, 0),
            (0, BlockCoord::MIN_Y - 1, 0),
            (0, 0, BlockCoord::MAX_HORIZONTAL + 1),
            (0, 0, -BlockCoord::MAX_HORIZONTAL - 1),
        ];
        for (x, y, z) in invalid_blocks {
            assert_eq!(BlockCoord::new(x, y, z), Err(EncodeError::OutOfBounds));
            let mutated = BlockCoord { x, y, z };
            assert_eq!(encode_wire(&mutated), Err(EncodeError::OutOfBounds));
            let mut raw = Vec::with_capacity(12);
            raw.extend_from_slice(&x.to_le_bytes());
            raw.extend_from_slice(&y.to_le_bytes());
            raw.extend_from_slice(&z.to_le_bytes());
            assert_eq!(
                decode_wire::<BlockCoord>(&raw),
                Err(DecodeError::OutOfBounds)
            );
        }
        assert_eq!(
            decode_wire::<BlockCoord>(&[0; 11]),
            Err(DecodeError::Truncated)
        );

        let valid_chunks = [
            (0, 0),
            (-ChunkCoord::MAX_HORIZONTAL, ChunkCoord::MAX_HORIZONTAL),
            (ChunkCoord::MAX_HORIZONTAL, -ChunkCoord::MAX_HORIZONTAL),
        ];
        for (x, z) in valid_chunks {
            let c = ChunkCoord::new(x, z).expect("in-bounds chunk coord");
            let wire = encode_wire(&c).expect("encode chunk coord");
            assert_eq!(wire.len(), 8);
            assert_eq!(decode_wire::<ChunkCoord>(&wire), Ok(c));
        }
        let invalid_chunks = [
            (ChunkCoord::MAX_HORIZONTAL + 1, 0),
            (-ChunkCoord::MAX_HORIZONTAL - 1, 0),
            (0, ChunkCoord::MAX_HORIZONTAL + 1),
            (0, -ChunkCoord::MAX_HORIZONTAL - 1),
        ];
        for (x, z) in invalid_chunks {
            assert_eq!(ChunkCoord::new(x, z), Err(EncodeError::OutOfBounds));
            let mutated = ChunkCoord { x, z };
            assert_eq!(encode_wire(&mutated), Err(EncodeError::OutOfBounds));
            let mut raw = Vec::with_capacity(8);
            raw.extend_from_slice(&x.to_le_bytes());
            raw.extend_from_slice(&z.to_le_bytes());
            assert_eq!(
                decode_wire::<ChunkCoord>(&raw),
                Err(DecodeError::OutOfBounds)
            );
        }
        assert_eq!(
            decode_wire::<ChunkCoord>(&[0; 7]),
            Err(DecodeError::Truncated)
        );
    }

    #[test]
    fn vec3_f64_round_trip_and_rejects_non_finite() {
        let valid = Vec3F64::new(-12.5, 64.25, 999.75).expect("finite vec3");
        let wire = encode_wire(&valid).expect("encode vec3");
        assert_eq!(wire.len(), 24);
        assert_eq!(decode_wire::<Vec3F64>(&wire), Ok(valid));

        let bad_cases = [
            (f64::NAN, 0.0, 0.0),
            (0.0, f64::INFINITY, 0.0),
            (0.0, 0.0, f64::NEG_INFINITY),
        ];
        for (x, y, z) in bad_cases {
            assert_eq!(Vec3F64::new(x, y, z), Err(EncodeError::NotFinite));
            assert_eq!(
                encode_wire(&Vec3F64 { x, y, z }),
                Err(EncodeError::NotFinite)
            );
            let mut raw = Vec::with_capacity(24);
            raw.extend_from_slice(&x.to_le_bytes());
            raw.extend_from_slice(&y.to_le_bytes());
            raw.extend_from_slice(&z.to_le_bytes());
            assert_eq!(decode_wire::<Vec3F64>(&raw), Err(DecodeError::NotFinite));
        }
        assert_eq!(
            decode_wire::<Vec3F64>(&[0; 23]),
            Err(DecodeError::Truncated)
        );
    }

    #[test]
    fn namespaced_id_and_short_text_validate_bounds_utf8_and_oom() {
        let max_id = format!("a:{}", "b".repeat(NamespacedId::MAX_BYTES - 2));
        assert_eq!(max_id.len(), NamespacedId::MAX_BYTES);
        for valid in ["minecraft:stone", "arrow:sub/path_1-2.3", max_id.as_str()] {
            let id = NamespacedId::new(valid).expect("valid namespaced id");
            assert_eq!(id.as_str(), valid);
            let wire = encode_wire(&id).expect("encode id");
            assert_eq!(decode_wire::<NamespacedId>(&wire), Ok(id));
        }
        let too_long_id = format!("a:{}", "b".repeat(NamespacedId::MAX_BYTES - 1));
        for bad in [
            "",
            "stone",
            ":stone",
            "minecraft:",
            "minecraft:a:b",
            "Minecraft:stone",
            "minecraft:Stone",
            "my/ns:path",
            "minecraft:has space",
            "minecraft:back\\slash",
            too_long_id.as_str(),
        ] {
            assert_eq!(
                NamespacedId::new(bad),
                Err(EncodeError::InvalidIdentifier),
                "bad={bad}"
            );
            assert_eq!(
                encode_wire(&NamespacedId(bad.to_owned())),
                Err(EncodeError::InvalidIdentifier),
                "put bad={bad}"
            );
            let mut raw = (bad.len() as u32).to_le_bytes().to_vec();
            raw.extend_from_slice(bad.as_bytes());
            let expected = if bad.len() > NamespacedId::MAX_BYTES {
                DecodeError::TextTooLong(bad.len() as u32)
            } else {
                DecodeError::InvalidIdentifier
            };
            assert_eq!(
                decode_wire::<NamespacedId>(&raw),
                Err(expected),
                "wire bad={bad}"
            );
        }
        // Anti-OOM huge length prefix and invalid UTF-8
        assert_eq!(
            decode_wire::<NamespacedId>(&u32::MAX.to_le_bytes()),
            Err(DecodeError::TextTooLong(u32::MAX))
        );
        let mut bad_utf8 = 4u32.to_le_bytes().to_vec();
        bad_utf8.extend_from_slice(&[b'a', b':', 0xff, 0xfe]);
        assert_eq!(
            decode_wire::<NamespacedId>(&bad_utf8),
            Err(DecodeError::NotUtf8)
        );
        assert_eq!(
            decode_wire::<NamespacedId>(&10u32.to_le_bytes()),
            Err(DecodeError::Truncated)
        );

        // ShortText: empty, UTF-8 multibyte at exact 256-byte boundary, and 257-byte rejection
        let exact_utf8 = "가".repeat(85) + "!"; // 85 * 3 + 1 = 256 bytes
        assert_eq!(exact_utf8.len(), ShortText::MAX_BYTES);
        for valid in ["", "hello world", exact_utf8.as_str()] {
            let text = ShortText::new(valid).expect("valid short text");
            assert_eq!(text.as_str(), valid);
            let wire = encode_wire(&text).expect("encode short text");
            assert_eq!(decode_wire::<ShortText>(&wire), Ok(text));
        }
        let over_short = "x".repeat(ShortText::MAX_BYTES + 1);
        assert_eq!(
            ShortText::new(&over_short),
            Err(EncodeError::TextTooLong(ShortText::MAX_BYTES + 1))
        );
        assert_eq!(
            encode_wire(&ShortText(over_short.clone())),
            Err(EncodeError::TextTooLong(ShortText::MAX_BYTES + 1))
        );
        let mut over_wire = ((ShortText::MAX_BYTES + 1) as u32).to_le_bytes().to_vec();
        over_wire.extend_from_slice(over_short.as_bytes());
        assert_eq!(
            decode_wire::<ShortText>(&over_wire),
            Err(DecodeError::TextTooLong((ShortText::MAX_BYTES + 1) as u32))
        );
        assert_eq!(
            decode_wire::<ShortText>(&u32::MAX.to_le_bytes()),
            Err(DecodeError::TextTooLong(u32::MAX))
        );
        let mut invalid_utf8 = 2u32.to_le_bytes().to_vec();
        invalid_utf8.extend_from_slice(&[0xc3, 0x28]);
        assert_eq!(
            decode_wire::<ShortText>(&invalid_utf8),
            Err(DecodeError::NotUtf8)
        );
    }

    #[test]
    fn tag_list_and_text_list_enforce_item_cap_and_anti_oom() {
        let empty_tags = TagList::new(Vec::new()).expect("empty tag list");
        assert!(empty_tags.as_slice().is_empty());
        assert_eq!(
            decode_wire::<TagList>(&encode_wire(&empty_tags).unwrap()),
            Ok(empty_tags)
        );

        let full_tags: Vec<NamespacedId> = (0..TagList::MAX_ITEMS)
            .map(|i| NamespacedId::new(format!("minecraft:tag_{i}")).unwrap())
            .collect();
        let tags = TagList::new(full_tags.clone()).expect("64 tags");
        assert_eq!(tags.as_slice().len(), TagList::MAX_ITEMS);
        let wire = encode_wire(&tags).expect("encode 64 tags");
        assert_eq!(decode_wire::<TagList>(&wire), Ok(tags));

        let mut over_tags = full_tags;
        over_tags.push(NamespacedId::new("minecraft:extra").unwrap());
        assert_eq!(
            TagList::new(over_tags.clone()),
            Err(EncodeError::TooManyItems(65))
        );
        assert_eq!(
            encode_wire(&TagList(over_tags)),
            Err(EncodeError::TooManyItems(65))
        );
        assert_eq!(
            decode_wire::<TagList>(&65u32.to_le_bytes()),
            Err(DecodeError::TooManyItems(65))
        );
        assert_eq!(
            decode_wire::<TagList>(&u32::MAX.to_le_bytes()),
            Err(DecodeError::TooManyItems(u32::MAX))
        );
        // Anti-OOM pre-check: count=64 needs at least 64*4=256 bytes remaining
        let mut short_oom = 64u32.to_le_bytes().to_vec();
        short_oom.extend_from_slice(&[0u8; 255]);
        assert_eq!(
            decode_wire::<TagList>(&short_oom),
            Err(DecodeError::Truncated)
        );
        // Invalid element inside wire list
        let mut bad_elem = 1u32.to_le_bytes().to_vec();
        bad_elem.extend_from_slice(&3u32.to_le_bytes());
        bad_elem.extend_from_slice(b"BAD");
        assert_eq!(
            decode_wire::<TagList>(&bad_elem),
            Err(DecodeError::InvalidIdentifier)
        );

        let empty_texts = TextList::new(Vec::new()).expect("empty text list");
        assert!(empty_texts.as_slice().is_empty());
        assert_eq!(
            decode_wire::<TextList>(&encode_wire(&empty_texts).unwrap()),
            Ok(empty_texts)
        );

        let full_texts: Vec<ShortText> = (0..TextList::MAX_ITEMS)
            .map(|i| ShortText::new(format!("line {i}")).unwrap())
            .collect();
        let texts = TextList::new(full_texts.clone()).expect("64 texts");
        assert_eq!(texts.as_slice().len(), TextList::MAX_ITEMS);
        let wire = encode_wire(&texts).expect("encode 64 texts");
        assert_eq!(decode_wire::<TextList>(&wire), Ok(texts));

        let mut over_texts = full_texts;
        over_texts.push(ShortText::new("overflow").unwrap());
        assert_eq!(
            TextList::new(over_texts.clone()),
            Err(EncodeError::TooManyItems(65))
        );
        assert_eq!(
            encode_wire(&TextList(over_texts)),
            Err(EncodeError::TooManyItems(65))
        );
        assert_eq!(
            decode_wire::<TextList>(&65u32.to_le_bytes()),
            Err(DecodeError::TooManyItems(65))
        );
        assert_eq!(
            decode_wire::<TextList>(&short_oom),
            Err(DecodeError::Truncated)
        );
    }

    #[test]
    fn item_stack_spec_and_component_entry_spec_reject_bounds_and_non_canonical_bools() {
        let zero_stack = ItemStackSpec {
            item_id: NamespacedId::new("minecraft:air").unwrap(),
            count: 0,
            damage: 0,
            custom_name: None,
            component_count: 0,
        };
        assert_eq!(
            decode_wire::<ItemStackSpec>(&encode_wire(&zero_stack).unwrap()),
            Ok(zero_stack)
        );

        let max_stack = ItemStackSpec {
            item_id: NamespacedId::new("minecraft:diamond_sword").unwrap(),
            count: 99,
            damage: 1234,
            custom_name: Some(ShortText::new("Excalibur").unwrap()),
            component_count: DATA_COMPONENT_COUNT as u16,
        };
        let stack_wire = encode_wire(&max_stack).expect("encode max item stack");
        assert_eq!(
            decode_wire::<ItemStackSpec>(&stack_wire),
            Ok(max_stack.clone())
        );

        let mut over_count = max_stack.clone();
        over_count.count = 100;
        assert_eq!(encode_wire(&over_count), Err(EncodeError::OutOfBounds));
        // Mutate count byte in valid wire directly after item_id (4 + len("minecraft:diamond_sword") = 27)
        let count_offset = 4 + "minecraft:diamond_sword".len();
        let mut wire_bad_count = stack_wire.clone();
        wire_bad_count[count_offset] = 100;
        assert_eq!(
            decode_wire::<ItemStackSpec>(&wire_bad_count),
            Err(DecodeError::OutOfBounds)
        );

        let mut over_components = max_stack.clone();
        over_components.component_count = DATA_COMPONENT_COUNT as u16 + 1;
        assert_eq!(
            encode_wire(&over_components),
            Err(EncodeError::TooManyItems(DATA_COMPONENT_COUNT as u32 + 1))
        );
        let mut wire_bad_comp_count = stack_wire.clone();
        let tail = wire_bad_comp_count.len() - 2;
        wire_bad_comp_count[tail..]
            .copy_from_slice(&(DATA_COMPONENT_COUNT as u16 + 1).to_le_bytes());
        assert_eq!(
            decode_wire::<ItemStackSpec>(&wire_bad_comp_count),
            Err(DecodeError::TooManyItems(DATA_COMPONENT_COUNT as u32 + 1))
        );

        // Non-canonical Option discriminant on custom_name (offset = count_offset + 1 + 4)
        let mut wire_non_canon_opt = stack_wire.clone();
        wire_non_canon_opt[count_offset + 5] = 2;
        assert_eq!(
            decode_wire::<ItemStackSpec>(&wire_non_canon_opt),
            Err(DecodeError::NonCanonical(2))
        );

        // ComponentEntrySpec round-trip at boundaries 0 and DATA_COMPONENT_COUNT - 1
        let comp_first = ComponentEntrySpec {
            component_id: 0,
            present: false,
            int_value: i64::MIN,
            float_value: -0.25,
            flag: false,
            text_value: None,
        };
        assert_eq!(
            decode_wire::<ComponentEntrySpec>(&encode_wire(&comp_first).unwrap()),
            Ok(comp_first)
        );

        let comp_last = ComponentEntrySpec {
            component_id: (DATA_COMPONENT_COUNT - 1) as u16,
            present: true,
            int_value: i64::MAX,
            float_value: 3.5,
            flag: true,
            text_value: Some(ShortText::new("lore").unwrap()),
        };
        let comp_wire = encode_wire(&comp_last).expect("encode component entry");
        assert_eq!(
            decode_wire::<ComponentEntrySpec>(&comp_wire),
            Ok(comp_last.clone())
        );

        // component_id == DATA_COMPONENT_COUNT rejected on encode & decode
        let mut bad_id = comp_last.clone();
        bad_id.component_id = DATA_COMPONENT_COUNT as u16;
        assert_eq!(encode_wire(&bad_id), Err(EncodeError::OutOfBounds));
        let mut wire_bad_id = comp_wire.clone();
        wire_bad_id[..2].copy_from_slice(&(DATA_COMPONENT_COUNT as u16).to_le_bytes());
        assert_eq!(
            decode_wire::<ComponentEntrySpec>(&wire_bad_id),
            Err(DecodeError::OutOfBounds)
        );

        // Non-finite float_value rejected on encode & decode
        for bad_f in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut bad_float = comp_last.clone();
            bad_float.float_value = bad_f;
            assert_eq!(encode_wire(&bad_float), Err(EncodeError::NotFinite));
            let mut wire_bad_float = comp_wire.clone();
            // Layout: component_id(2) + present(1) + int_value(8) = offset 11
            wire_bad_float[11..15].copy_from_slice(&bad_f.to_le_bytes());
            assert_eq!(
                decode_wire::<ComponentEntrySpec>(&wire_bad_float),
                Err(DecodeError::NotFinite)
            );
        }

        // Non-canonical booleans on present (offset 2), flag (offset 15), and Option tag (offset 16)
        for (offset, bad_byte) in [(2usize, 2u8), (15, 0xff), (16, 3)] {
            let mut wire_bad_bool = comp_wire.clone();
            wire_bad_bool[offset] = bad_byte;
            assert_eq!(
                decode_wire::<ComponentEntrySpec>(&wire_bad_bool),
                Err(DecodeError::NonCanonical(bad_byte))
            );
        }
        assert_eq!(
            decode_wire::<ComponentEntrySpec>(&comp_wire[..10]),
            Err(DecodeError::Truncated)
        );
    }

    #[test]
    fn opaque_bytes_round_trip_cap_binary_passthrough_and_anti_oom() {
        let empty = OpaqueBytes::new(Vec::new()).expect("empty opaque bytes");
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        assert_eq!(empty.as_bytes(), b"");
        let empty_wire = encode_wire(&empty).expect("encode empty opaque");
        assert_eq!(empty_wire, 0u32.to_le_bytes());
        assert_eq!(decode_wire::<OpaqueBytes>(&empty_wire), Ok(empty));

        // Arbitrary non-UTF-8 binary payload passes through without host-side parsing
        let raw_bin = vec![0x00, 0xff, 0x80, 0xfe, 0xc3, 0x28, 0x01, 0x7f];
        let opaque = OpaqueBytes::from_slice(&raw_bin).expect("binary opaque");
        assert!(!opaque.is_empty());
        assert_eq!(opaque.len(), raw_bin.len());
        assert_eq!(opaque.as_bytes(), raw_bin.as_slice());
        let wire = encode_wire(&opaque).expect("encode binary opaque");
        let mut expected_wire = (raw_bin.len() as u32).to_le_bytes().to_vec();
        expected_wire.extend_from_slice(&raw_bin);
        assert_eq!(wire, expected_wire);
        let decoded = decode_wire::<OpaqueBytes>(&wire).expect("decode binary opaque");
        assert_eq!(decoded, opaque);
        assert_eq!(decoded.into_bytes(), raw_bin);

        // Exact 65_536-byte cap succeeds
        let max_payload = vec![0xa5u8; OpaqueBytes::MAX_BYTES];
        let max_opaque = OpaqueBytes::new(max_payload.clone()).expect("exact max cap");
        assert_eq!(max_opaque.len(), OpaqueBytes::MAX_BYTES);
        let max_wire = encode_wire(&max_opaque).expect("encode max opaque");
        assert_eq!(max_wire.len(), 4 + OpaqueBytes::MAX_BYTES);
        assert_eq!(decode_wire::<OpaqueBytes>(&max_wire), Ok(max_opaque));

        // Over-capacity (65_537) rejected symmetrically on new, from_slice, put, and take
        let over = vec![0x5au8; OpaqueBytes::MAX_BYTES + 1];
        assert_eq!(
            OpaqueBytes::new(over.clone()),
            Err(EncodeError::PayloadCapacity(OpaqueBytes::MAX_BYTES + 1))
        );
        assert_eq!(
            OpaqueBytes::from_slice(&over),
            Err(EncodeError::PayloadCapacity(OpaqueBytes::MAX_BYTES + 1))
        );
        assert_eq!(
            encode_wire(&OpaqueBytes(over)),
            Err(EncodeError::PayloadCapacity(OpaqueBytes::MAX_BYTES + 1))
        );
        assert_eq!(
            decode_wire::<OpaqueBytes>(&((OpaqueBytes::MAX_BYTES + 1) as u32).to_le_bytes()),
            Err(DecodeError::PayloadCapacity(OpaqueBytes::MAX_BYTES + 1))
        );
        assert_eq!(
            decode_wire::<OpaqueBytes>(&u32::MAX.to_le_bytes()),
            Err(DecodeError::PayloadCapacity(u32::MAX as usize))
        );

        // Anti-OOM truncation: valid cap length with insufficient bytes fails without allocating
        let mut truncated_max = (OpaqueBytes::MAX_BYTES as u32).to_le_bytes().to_vec();
        truncated_max.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(
            decode_wire::<OpaqueBytes>(&truncated_max),
            Err(DecodeError::Truncated)
        );
        assert_eq!(
            decode_wire::<OpaqueBytes>(&[0, 1, 2]),
            Err(DecodeError::Truncated)
        );

        // Trailing bytes rejected
        let mut with_trailing = wire;
        with_trailing.push(0x99);
        assert_eq!(
            decode_wire::<OpaqueBytes>(&with_trailing),
            Err(DecodeError::TrailingBytes(1))
        );
    }

    #[test]
    fn data_component_patch_wire_round_trip_and_bounds() {
        use crate::data_components::{ComponentValue, DataComponentId, Food, Weapon};
        use std::collections::BTreeMap;

        // Empty patch round-trip
        let empty = DataComponentPatch::new();
        let empty_wire = encode_wire(&empty).expect("encode empty patch");
        assert_eq!(decode_wire::<DataComponentPatch>(&empty_wire), Ok(empty));

        // Structured MC 26.3 components + tombstone round-trip
        let mut patch = DataComponentPatch::new();
        patch
            .set(
                DataComponentId::Food,
                ComponentValue::Food(Food {
                    nutrition: 8,
                    saturation: 12.8,
                    can_always_eat: true,
                }),
            )
            .expect("set food");
        patch
            .set(
                DataComponentId::Weapon,
                ComponentValue::Weapon(Weapon {
                    item_damage_per_attack: 2,
                    disable_blocking_for_seconds: 5.0,
                }),
            )
            .expect("set weapon");
        patch
            .set(
                DataComponentId::Enchantments,
                ComponentValue::Enchantments(BTreeMap::from([(
                    "minecraft:sharpness".to_owned(),
                    5,
                )])),
            )
            .expect("set enchantments");
        patch
            .set(DataComponentId::Damage, ComponentValue::Int(17))
            .expect("set damage");
        patch.remove(DataComponentId::Unbreakable);

        let wire = encode_wire(&patch).expect("encode structured patch");
        assert_eq!(decode_wire::<DataComponentPatch>(&wire), Ok(patch));

        // Over-capacity wire length rejected before reading (anti-OOM)
        assert_eq!(
            decode_wire::<DataComponentPatch>(
                &((MAX_DATA_COMPONENT_PATCH_WIRE_BYTES + 1) as u32).to_le_bytes()
            ),
            Err(DecodeError::PayloadCapacity(
                MAX_DATA_COMPONENT_PATCH_WIRE_BYTES + 1
            ))
        );
        assert_eq!(
            decode_wire::<DataComponentPatch>(&u32::MAX.to_le_bytes()),
            Err(DecodeError::PayloadCapacity(u32::MAX as usize))
        );

        // Anti-OOM truncated buffer with legal cap
        let mut truncated = (MAX_DATA_COMPONENT_PATCH_WIRE_BYTES as u32)
            .to_le_bytes()
            .to_vec();
        truncated.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(
            decode_wire::<DataComponentPatch>(&truncated),
            Err(DecodeError::Truncated)
        );

        // Bad DCP1 magic inside wire payload
        let mut bad_magic = 12u32.to_le_bytes().to_vec();
        bad_magic.extend_from_slice(b"NOPE00000000");
        assert_eq!(
            decode_wire::<DataComponentPatch>(&bad_magic),
            Err(DecodeError::BadMagic)
        );

        // Unknown component ID inside wire payload
        let mut unknown_id_dcp = b"DCP1".to_vec();
        unknown_id_dcp.extend_from_slice(&0u32.to_le_bytes());
        unknown_id_dcp.extend_from_slice(&1u32.to_le_bytes());
        unknown_id_dcp.extend_from_slice(&122u16.to_le_bytes());
        let mut unknown_wire = (unknown_id_dcp.len() as u32).to_le_bytes().to_vec();
        unknown_wire.extend_from_slice(&unknown_id_dcp);
        assert_eq!(
            decode_wire::<DataComponentPatch>(&unknown_wire),
            Err(DecodeError::OutOfBounds)
        );

        // Oversized encoded patch rejected symmetrically on encode
        let mut huge = DataComponentPatch::new();
        huge.set(
            DataComponentId::CustomData,
            ComponentValue::RawNbt(vec![0u8; MAX_DATA_COMPONENT_PATCH_WIRE_BYTES]),
        )
        .expect("within raw nbt limit");
        assert!(matches!(
            encode_wire(&huge),
            Err(EncodeError::PayloadCapacity(_))
        ));

        // Trailing bytes rejected
        let mut trailing = wire;
        trailing.push(0xAA);
        assert_eq!(
            decode_wire::<DataComponentPatch>(&trailing),
            Err(DecodeError::TrailingBytes(1))
        );
    }
}
