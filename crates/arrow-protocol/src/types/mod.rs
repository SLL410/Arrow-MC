//! Zero-copy / `BytesMut`-friendly wire primitives and codec helpers.

mod bitset;
mod cursor;
mod geometry;
mod strings;
mod varint;

pub use bitset::{BitSet, FixedBitSet};
pub use cursor::{PacketReader, PacketWriter};
pub use geometry::{
    Angle, BlockPos, read_dvec3_f64, read_lp_vec3, read_quat_f32, read_vec3_f32, write_dvec3_f64,
    write_lp_vec3, write_quat_f32, write_vec3_f32,
};
pub use strings::{
    Identifier, offline_player_uuid, read_prefixed_bytes, read_str, read_string, read_uuid,
    write_prefixed_bytes, write_string, write_uuid,
};
pub use varint::{
    encode_varint_stack, peek_varint, read_optional_varint, read_varint, read_varlong, varint_len,
    varlong_len, write_optional_varint, write_varint, write_varlong,
};

use bytes::{BufMut, BytesMut};
use glam::{DVec3, Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;
use uuid::Uuid;

use crate::state::ProtocolState;

/// Default maximum string length in UTF-16 code units (standard Java protocol cap).
pub const DEFAULT_MAX_STRING_CHARS: usize = 32_767;

/// Default maximum length-prefixed collection / byte-array count to guard against DoS.
pub const DEFAULT_MAX_ARRAY_LEN: usize = 1_048_576;

/// Errors produced during wire decoding, encoding, framing, or NBT processing.
#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("unexpected end of buffer: needed {needed} bytes, had {remaining}")]
    UnexpectedEof { needed: usize, remaining: usize },

    #[error("varint exceeds maximum 5 bytes")]
    VarIntTooLong,

    #[error("varlong exceeds maximum 10 bytes")]
    VarLongTooLong,

    #[error("string length {len} exceeds maximum {max} (max_chars={max_chars})")]
    StringTooLong {
        len: usize,
        max: usize,
        max_chars: usize,
    },

    #[error("invalid utf-8 string: {0}")]
    InvalidUtf8(#[from] std::str::Utf8Error),

    #[error("invalid identifier: {0}")]
    InvalidIdentifier(String),

    #[error("length-prefixed array/bytes {len} exceeds maximum {max}")]
    LengthExceedsLimit { len: usize, max: usize },

    #[error("negative length prefix: {0}")]
    NegativeLength(i32),

    #[error("invalid enum discriminant {value} for {kind}")]
    InvalidDiscriminant { kind: &'static str, value: i32 },

    #[error("packet frame length {len} exceeds maximum {max}")]
    FrameTooLarge { len: usize, max: usize },

    #[error("compressed packet uncompressed length {len} below threshold {threshold}")]
    CompressedBelowThreshold { len: usize, threshold: usize },

    #[error("compression error: {0}")]
    Compression(String),

    #[error("nbt error: {0}")]
    Nbt(String),

    #[error("trailing bytes ({remaining}) after decoding packet id {packet_id:#x}")]
    TrailingBytes { packet_id: i32, remaining: usize },

    #[error("packet not valid in protocol state {state:?}")]
    WrongState { state: ProtocolState },
}

pub type ProtocolResult<T> = Result<T, ProtocolError>;

// ---------------------------------------------------------------------------
// VarInt / VarLong
// ---------------------------------------------------------------------------
