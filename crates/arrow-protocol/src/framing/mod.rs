//! Packet framing (length-prefixed + optional zlib compression),
//! zero-copy broadcast wrappers (`RawPacket`, `EncodedPacket`), and
//! zero-allocation AES-128-CFB8 stream encryption.

mod stream_cipher;
mod compressor;
mod framer;
mod packet;
mod reusable;

pub use stream_cipher::{PacketDecryptor, PacketEncryptor, StreamCipher};
pub use compressor::{Compressor, Flate2Compressor};
pub use framer::PacketFramer;
pub use packet::{EncodedPacket, PacketMeta, RawPacket, TaggedPacket};
pub use reusable::ReusableFramer;

use reusable::{decode_uncompressed_packet, peek_compressed_packet_id};

use aes::Aes128;
use bytes::{Buf, BufMut, Bytes, BytesMut};
use cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::{Compression, Decompress, FlushDecompress, Status};
use std::io::{Read, Write};

use crate::packets::ClientboundPacket;
use crate::types::{
    ProtocolError, ProtocolResult, encode_varint_stack, peek_varint, read_varint, varint_len,
    write_varint,
};

/// Maximum wire frame length permitted by Minecraft's 21-bit VarInt frame length header (`2^21 - 1`).
pub const MAX_VARINT21_FRAME_LEN: usize = 2_097_151;

/// Default maximum wire frame length (2 MiB - 1, matching 3-byte VarInt protocol limit).
pub const DEFAULT_MAX_FRAME_LEN: usize = MAX_VARINT21_FRAME_LEN;

/// Default maximum uncompressed packet length (8 MiB, zip-bomb defense).
pub const DEFAULT_MAX_UNCOMPRESSED_LEN: usize = 8_388_608;
