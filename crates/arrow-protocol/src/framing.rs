//! Packet framing (length-prefixed + optional zlib compression),
//! zero-copy broadcast wrappers (`RawPacket`, `EncodedPacket`), and
//! zero-allocation AES-128-CFB8 stream encryption.

use aes::Aes128;
use bytes::{Buf, BufMut, Bytes, BytesMut};
use cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use flate2::{Compression, Decompress, FlushDecompress, Status};
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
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

/// Unframed decoded or pre-encoded packet (`packet_id` + payload bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPacket {
    pub id: i32,
    pub payload: Bytes,
}

impl RawPacket {
    #[inline]
    pub fn new(id: i32, payload: Bytes) -> Self {
        Self { id, payload }
    }
}

/// Pre-framed wire bytes (including `PacketLength` VarInt and any compression header).
///
/// Cloning an `EncodedPacket` is an O(1) atomic refcount bump (`Bytes::clone()`),
/// enabling 1-encode -> N-viewer zero-copy broadcast across connections.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EncodedPacket(pub Bytes);

impl EncodedPacket {
    #[inline]
    pub fn new(bytes: Bytes) -> Self {
        Self(bytes)
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    #[inline]
    pub fn into_bytes(self) -> Bytes {
        self.0
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl AsRef<[u8]> for EncodedPacket {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl From<Bytes> for EncodedPacket {
    #[inline]
    fn from(value: Bytes) -> Self {
        Self(value)
    }
}

impl From<BytesMut> for EncodedPacket {
    #[inline]
    fn from(value: BytesMut) -> Self {
        Self(value.freeze())
    }
}

/// Provenance emitted only after successful framing by a built-in encoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacketMeta {
    packet_id: i32,
    compression_threshold: Option<usize>,
    max_frame_bytes: usize,
}

impl PacketMeta {
    pub fn packet_id(&self) -> i32 { self.packet_id }
    pub fn compression_threshold(&self) -> Option<usize> { self.compression_threshold }
    pub fn max_frame_bytes(&self) -> usize { self.max_frame_bytes }

    /// Non-default decompression limits use the existing frame validation.
    pub fn matches_profile<C: Compressor>(&self, framer: &PacketFramer<C>) -> bool {
        framer.trusted_encoder
            && framer.max_uncompressed_len == DEFAULT_MAX_UNCOMPRESSED_LEN
            && self.compression_threshold == framer.compression_threshold
            && self.max_frame_bytes == framer.max_frame_len
    }
}

/// Immutable association between one encoded packet and its encoder proof.
/// Consuming into a raw packet intentionally drops the proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaggedPacket {
    packet: EncodedPacket,
    meta: Option<PacketMeta>,
}

impl TaggedPacket {
    pub fn packet(&self) -> &EncodedPacket { &self.packet }
    pub fn into_packet(self) -> EncodedPacket { self.packet }
    pub fn as_bytes(&self) -> &[u8] { self.packet.as_bytes() }
    pub fn len(&self) -> usize { self.packet.len() }
    pub fn is_empty(&self) -> bool { self.packet.is_empty() }
    pub fn verified_meta(&self) -> Option<PacketMeta> { self.meta }
}

// ---------------------------------------------------------------------------
// Pluggable Compressor trait + default flate2 backend
// ---------------------------------------------------------------------------

/// Pluggable zlib compressor trait so high-throughput backends (e.g. `libdeflater`)
/// can replace `flate2` without changing framing or runtime callers.
pub trait Compressor: Send + Sync {
    /// Compresses `input` into `out` (appending to `out` after caller clears it).
    fn compress(&self, input: &[u8], out: &mut Vec<u8>) -> ProtocolResult<()>;

    /// Decompresses `input` into `out`, enforcing exact `expected_len` to defend against zip bombs.
    fn decompress(&self, input: &[u8], expected_len: usize, out: &mut Vec<u8>) -> ProtocolResult<()>;
}

/// Default zlib compressor backed by `flate2`.
#[derive(Debug, Clone, Copy)]
pub struct Flate2Compressor {
    level: Compression,
}

impl Flate2Compressor {
    #[inline]
    pub const fn new(level: Compression) -> Self {
        Self { level }
    }

    /// Fast compression tuned for real-time game servers (level 1).
    #[inline]
    pub const fn fast() -> Self {
        Self {
            level: Compression::fast(),
        }
    }
}

impl Default for Flate2Compressor {
    #[inline]
    fn default() -> Self {
        Self {
            level: Compression::default(),
        }
    }
}

impl Compressor for Flate2Compressor {
    fn compress(&self, input: &[u8], out: &mut Vec<u8>) -> ProtocolResult<()> {
        out.clear();
        let mut encoder = ZlibEncoder::new(out, self.level);
        encoder
            .write_all(input)
            .map_err(|e| ProtocolError::Compression(e.to_string()))?;
        encoder
            .finish()
            .map_err(|e| ProtocolError::Compression(e.to_string()))?;
        Ok(())
    }

    fn decompress(&self, input: &[u8], expected_len: usize, out: &mut Vec<u8>) -> ProtocolResult<()> {
        out.clear();
        out.reserve(expected_len);
        let decoder = ZlibDecoder::new(input);
        // Cap read to expected_len + 1 to detect oversized zip-bomb payloads safely.
        let mut limited = decoder.take((expected_len as u64).saturating_add(1));
        limited
            .read_to_end(out)
            .map_err(|e| ProtocolError::Compression(e.to_string()))?;
        if out.len() != expected_len {
            return Err(ProtocolError::Compression(format!(
                "decompressed size mismatch: expected {expected_len}, got {}",
                out.len()
            )));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// PacketFramer
// ---------------------------------------------------------------------------

/// Stateful framing & compression codec for Minecraft protocol streams.
#[derive(Debug, Clone)]
pub struct PacketFramer<C: Compressor = Flate2Compressor> {
    compression_threshold: Option<usize>,
    max_frame_len: usize,
    max_uncompressed_len: usize,
    compressor: C,
    // Only the built-in constructor can establish encoder provenance.
    trusted_encoder: bool,
}

impl PacketFramer<Flate2Compressor> {
    /// Creates a framer with compression disabled and default `Flate2Compressor`.
    pub fn new() -> Self {
        Self { trusted_encoder: true, ..Self::with_compressor(Flate2Compressor::fast()) }
    }
}

impl Default for PacketFramer<Flate2Compressor> {
    fn default() -> Self {
        Self::new()
    }
}

impl<C: Compressor> PacketFramer<C> {
    pub fn with_compressor(compressor: C) -> Self {
        Self {
            compression_threshold: None,
            max_frame_len: DEFAULT_MAX_FRAME_LEN,
            max_uncompressed_len: DEFAULT_MAX_UNCOMPRESSED_LEN,
            compressor,
            trusted_encoder: false,
        }
    }

    #[inline]
    pub const fn compression_threshold(&self) -> Option<usize> {
        self.compression_threshold
    }

    /// Enables or disables zlib compression (`None` = disabled, `Some(n)` = compress when len >= n).
    #[inline]
    pub fn set_compression_threshold(&mut self, threshold: Option<usize>) {
        self.compression_threshold = threshold;
    }

    #[inline]
    pub fn set_max_frame_len(&mut self, max_frame_len: usize) {
        self.max_frame_len = max_frame_len.clamp(1, MAX_VARINT21_FRAME_LEN);
    }

    #[inline]
    pub fn set_max_uncompressed_len(&mut self, max_uncompressed_len: usize) {
        self.max_uncompressed_len = max_uncompressed_len;
    }

    /// Encodes and frames a typed `ClientboundPacket` into `out`.
    pub fn encode_packet<P: ClientboundPacket>(
        &self,
        packet: &P,
        out: &mut BytesMut,
    ) -> ProtocolResult<()> {
        let start = out.len();
        let id_len = varint_len(P::PACKET_ID);
        let compression_header = usize::from(self.compression_threshold.is_some());
        // The outer length is VarInt21. Reserve its maximum space, the
        // optional zero DataLength, and the packet ID in the same allocation.
        let header_reserve = 3 + compression_header + id_len;
        let body_reserve = self.compression_threshold.unwrap_or(64).clamp(64, 256);
        out.reserve(header_reserve + body_reserve);
        out.resize(start + header_reserve, 0);
        // Encoders must see a logically empty body, not frame headers or
        // earlier appended packets (some enforce limits using buf.len()).
        let mut payload = out.split_off(start + header_reserve);
        let result = packet.encode(&mut payload).and_then(|()| {
            self.finish_encoded_packet(P::PACKET_ID, payload, out, start, header_reserve)
        });
        if result.is_err() {
            out.truncate(start);
        }
        result
    }

    fn finish_encoded_packet(
        &self,
        packet_id: i32,
        payload: BytesMut,
        out: &mut BytesMut,
        start: usize,
        header_reserve: usize,
    ) -> ProtocolResult<()> {
        let max_frame = self.max_frame_len.min(MAX_VARINT21_FRAME_LEN);
        if packet_id < 0 {
            return Err(ProtocolError::InvalidDiscriminant { kind: "packet_id", value: packet_id });
        }
        let uncompressed_len = varint_len(packet_id).checked_add(payload.len())
            .ok_or(ProtocolError::FrameTooLarge { len: usize::MAX, max: max_frame })?;
        if self.compression_threshold.is_some_and(|threshold| uncompressed_len >= threshold) {
            // Keep the existing compressed encoder, limits and exact bytes.
            out.truncate(start);
            return self.encode_raw(packet_id, &payload, out);
        }

        let compression_header = usize::from(self.compression_threshold.is_some());
        let frame_len = uncompressed_len.checked_add(compression_header)
            .ok_or(ProtocolError::FrameTooLarge { len: usize::MAX, max: max_frame })?;
        if frame_len > max_frame {
            return Err(ProtocolError::FrameTooLarge { len: frame_len, max: max_frame });
        }
        let (length_bytes, length_len) = encode_varint_stack(frame_len as i32);
        let (id_bytes, id_len) = encode_varint_stack(packet_id);
        let header_len = length_len + compression_header + id_len;
        let unused = header_reserve - header_len;
        // Discard unused headroom without moving the encoded body. On an
        // append only earlier bytes move; a standalone frame moves none.
        if unused != 0 {
            out.copy_within(..start, unused);
            out.advance(unused);
        }
        out[start..start + length_len].copy_from_slice(&length_bytes[..length_len]);
        if compression_header != 0 {
            out[start + length_len] = 0;
        }
        let id_at = start + length_len + compression_header;
        out[id_at..id_at + id_len].copy_from_slice(&id_bytes[..id_len]);
        // Contiguous split views rejoin without copying the body. BytesMut
        // safely falls back to copying only if the body outgrew its allocation.
        out.unsplit(payload);
        Ok(())
    }

    /// Encodes and frames a typed `ClientboundPacket` into a standalone shareable `EncodedPacket`.
    pub fn encode_to_encoded<P: ClientboundPacket>(&self, packet: &P) -> ProtocolResult<EncodedPacket> {
        let mut out = BytesMut::new();
        self.encode_packet(packet, &mut out)?;
        Ok(EncodedPacket(out.freeze()))
    }

    /// Encode once; custom compressors and non-default decompression limits
    /// never mint a proof that could bypass the receiver's original checks.
    pub fn encode_tagged<P: ClientboundPacket>(&self, packet: &P) -> ProtocolResult<TaggedPacket> {
        let encoded = self.encode_to_encoded(packet)?;
        let meta = (self.trusted_encoder && self.max_uncompressed_len == DEFAULT_MAX_UNCOMPRESSED_LEN)
            .then_some(PacketMeta { packet_id: P::PACKET_ID,
                compression_threshold: self.compression_threshold, max_frame_bytes: self.max_frame_len });
        Ok(TaggedPacket { packet: encoded, meta })
    }

    /// Frames a `(packet_id, payload)` pair directly into `out`.
    pub fn encode_raw(
        &self,
        packet_id: i32,
        payload: &[u8],
        out: &mut BytesMut,
    ) -> ProtocolResult<()> {
        let mut scratch_in = Vec::new();
        let mut scratch_comp = Vec::new();
        self.encode_raw_with_scratch(packet_id, payload, out, &mut scratch_in, &mut scratch_comp)
    }

    /// Frames a `(packet_id, payload)` pair directly into `out`, reusing caller scratch
    /// buffers to avoid heap allocations on compressed packets.
    ///
    /// When compression is enabled and `uncompressed_len < threshold`, takes the
    /// **uncompressed fast-path** (`DataLength = 0`, zero zlib invocation, zero scratch use).
    pub fn encode_raw_with_scratch(
        &self,
        packet_id: i32,
        payload: &[u8],
        out: &mut BytesMut,
        scratch_raw: &mut Vec<u8>,
        scratch_compressed: &mut Vec<u8>,
    ) -> ProtocolResult<()> {
        if packet_id < 0 {
            return Err(ProtocolError::InvalidDiscriminant {
                kind: "packet_id",
                value: packet_id,
            });
        }
        let max_frame = self.max_frame_len.min(MAX_VARINT21_FRAME_LEN);
        let id_len = varint_len(packet_id);
        let uncompressed_len = id_len
            .checked_add(payload.len())
            .ok_or(ProtocolError::FrameTooLarge {
                len: usize::MAX,
                max: max_frame,
            })?;
        let uncompressed_len_i32 =
            i32::try_from(uncompressed_len).map_err(|_| ProtocolError::FrameTooLarge {
                len: uncompressed_len,
                max: max_frame,
            })?;

        match self.compression_threshold {
            None => {
                if uncompressed_len > max_frame {
                    return Err(ProtocolError::FrameTooLarge {
                        len: uncompressed_len,
                        max: max_frame,
                    });
                }
                out.reserve(varint_len(uncompressed_len_i32) + uncompressed_len);
                write_varint(uncompressed_len_i32, out);
                write_varint(packet_id, out);
                out.extend_from_slice(payload);
            }
            Some(threshold) if uncompressed_len < threshold => {
                // Uncompressed fast-path: DataLength = 0 (1 byte).
                let frame_len =
                    1usize
                        .checked_add(uncompressed_len)
                        .ok_or(ProtocolError::FrameTooLarge {
                            len: usize::MAX,
                            max: max_frame,
                        })?;
                if frame_len > max_frame {
                    return Err(ProtocolError::FrameTooLarge {
                        len: frame_len,
                        max: max_frame,
                    });
                }
                let frame_len_i32 = frame_len as i32;
                out.reserve(varint_len(frame_len_i32) + frame_len);
                write_varint(frame_len_i32, out);
                out.put_u8(0); // VarInt(0) = uncompressed
                write_varint(packet_id, out);
                out.extend_from_slice(payload);
            }
            Some(_) => {
                if uncompressed_len > self.max_uncompressed_len {
                    return Err(ProtocolError::FrameTooLarge {
                        len: uncompressed_len,
                        max: self.max_uncompressed_len,
                    });
                }
                // Compressed path: assemble [VarInt(packet_id) || payload] in reusable scratch
                // using a stack-allocated 5-byte buffer for the packet ID (zero heap allocations).
                scratch_raw.clear();
                scratch_raw.reserve(uncompressed_len);
                let (id_bytes, id_written) = encode_varint_stack(packet_id);
                scratch_raw.extend_from_slice(&id_bytes[..id_written]);
                scratch_raw.extend_from_slice(payload);

                self.compressor.compress(scratch_raw, scratch_compressed)?;

                let data_len_varint = varint_len(uncompressed_len_i32);
                let frame_len = data_len_varint
                    .checked_add(scratch_compressed.len())
                    .ok_or(ProtocolError::FrameTooLarge {
                        len: usize::MAX,
                        max: max_frame,
                    })?;
                if frame_len > max_frame {
                    return Err(ProtocolError::FrameTooLarge {
                        len: frame_len,
                        max: max_frame,
                    });
                }
                let frame_len_i32 = frame_len as i32;
                out.reserve(varint_len(frame_len_i32) + frame_len);
                write_varint(frame_len_i32, out);
                write_varint(uncompressed_len_i32, out);
                out.extend_from_slice(scratch_compressed);
            }
        }
        Ok(())
    }

    /// Validates a **trusted outbound** single-frame envelope and returns its
    /// leading packet ID without copying the body. The compressed path inflates
    /// only the ID prefix, not the rest of the payload or its trailing checksum;
    /// this is not full zlib validation. Use `try_decode_frame` for inbound or
    /// other untrusted bytes.
    pub fn peek_packet_id(&self, frame: &[u8]) -> ProtocolResult<i32> {
        let Some((raw_len, header_len)) = peek_varint(frame)? else {
            if frame.len() >= 3 {
                return Err(ProtocolError::VarIntTooLong);
            }
            return Err(ProtocolError::UnexpectedEof { needed: 1, remaining: 0 });
        };
        if raw_len < 0 {
            return Err(ProtocolError::NegativeLength(raw_len));
        }
        let frame_len = raw_len as usize;
        let max_frame = self.max_frame_len.min(MAX_VARINT21_FRAME_LEN);
        if frame_len > max_frame {
            return Err(ProtocolError::FrameTooLarge { len: frame_len, max: max_frame });
        }
        if header_len > 3 {
            return Err(ProtocolError::VarIntTooLong);
        }
        let remaining = &frame[header_len..];
        if remaining.len() < frame_len {
            return Err(ProtocolError::UnexpectedEof { needed: frame_len, remaining: remaining.len() });
        }
        let (mut body, trailing) = remaining.split_at(frame_len);
        let packet_id = match self.compression_threshold {
            None => read_varint(&mut body)?,
            Some(threshold) => {
                let raw_data_len = read_varint(&mut body)?;
                if raw_data_len < 0 {
                    return Err(ProtocolError::NegativeLength(raw_data_len));
                }
                let data_len = raw_data_len as usize;
                if data_len == 0 {
                    read_varint(&mut body)?
                } else {
                    if data_len < threshold {
                        return Err(ProtocolError::CompressedBelowThreshold { len: data_len, threshold });
                    }
                    if data_len > self.max_uncompressed_len {
                        return Err(ProtocolError::FrameTooLarge { len: data_len, max: self.max_uncompressed_len });
                    }
                    peek_compressed_packet_id(body, data_len)?
                }
            }
        };
        if packet_id < 0 {
            return Err(ProtocolError::InvalidDiscriminant { kind: "packet_id", value: packet_id });
        }
        if !trailing.is_empty() {
            return Err(ProtocolError::TrailingBytes { packet_id, remaining: trailing.len() });
        }
        Ok(packet_id)
    }

    /// Attempts to decode the next complete frame from a streaming receive buffer.
    ///
    /// Returns:
    /// - `Ok(None)` when more bytes are needed from the socket (leaves `src` untouched).
    /// - `Ok(Some(RawPacket))` when a full frame was consumed and decoded.
    /// - `Err(_)` on malformed framing, oversized packet, or decompression failure.
    pub fn try_decode_frame(&self, src: &mut BytesMut) -> ProtocolResult<Option<RawPacket>> {
        let Some((raw_frame_len, header_len)) = peek_varint(src)? else {
            // Reject an incomplete prefix that already has 3 continuation bytes (cannot fit VarInt21).
            if src.len() >= 3 && (src[0] & 0x80) != 0 && (src[1] & 0x80) != 0 && (src[2] & 0x80) != 0 {
                return Err(ProtocolError::VarIntTooLong);
            }
            return Ok(None);
        };
        if raw_frame_len < 0 {
            return Err(ProtocolError::NegativeLength(raw_frame_len));
        }
        let max_frame = self.max_frame_len.min(MAX_VARINT21_FRAME_LEN);
        let frame_len = raw_frame_len as usize;
        if frame_len > max_frame {
            return Err(ProtocolError::FrameTooLarge {
                len: frame_len,
                max: max_frame,
            });
        }
        if header_len > 3 {
            return Err(ProtocolError::VarIntTooLong);
        }
        let total_needed = header_len
            .checked_add(frame_len)
            .ok_or(ProtocolError::FrameTooLarge {
                len: usize::MAX,
                max: max_frame,
            })?;
        if src.len() < total_needed {
            return Ok(None);
        }

        // Advance past frame length header and split exact frame bytes (zero copy).
        src.advance(header_len);
        let frame_bytes = src.split_to(frame_len).freeze();

        match self.compression_threshold {
            None => decode_uncompressed_packet(frame_bytes).map(Some),
            Some(threshold) => {
                let mut cursor: &[u8] = &frame_bytes;
                let data_len_raw = read_varint(&mut cursor)?;
                if data_len_raw < 0 {
                    return Err(ProtocolError::NegativeLength(data_len_raw));
                }
                let data_len = data_len_raw as usize;
                let consumed = frame_bytes.len() - cursor.len();

                if data_len == 0 {
                    // Uncompressed fast-path: zero-copy slice after the 0x00 data_length byte.
                    decode_uncompressed_packet(frame_bytes.slice(consumed..)).map(Some)
                } else {
                    if data_len < threshold {
                        return Err(ProtocolError::CompressedBelowThreshold {
                            len: data_len,
                            threshold,
                        });
                    }
                    if data_len > self.max_uncompressed_len {
                        return Err(ProtocolError::FrameTooLarge {
                            len: data_len,
                            max: self.max_uncompressed_len,
                        });
                    }
                    let mut decompressed = Vec::with_capacity(data_len);
                    self.compressor
                        .decompress(cursor, data_len, &mut decompressed)?;
                    decode_uncompressed_packet(Bytes::from(decompressed)).map(Some)
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ReusableFramer (single-owner outbound codec)
// ---------------------------------------------------------------------------

/// Single-owner outbound framer using reusable zlib state and scratch buffers.
/// Retains the existing `PacketFramer` framing and length-limit semantics.
/// Owned `EncodedPacket` bytes may retain the backing frame allocation, so
/// subsequent standalone frames can still need new capacity.
pub struct ReusableFramer {
    compression_threshold: Option<usize>,
    max_frame_len: usize,
    max_uncompressed_len: usize,
    compress: flate2::Compress,
    scratch_uncompressed: Vec<u8>,
    scratch_compressed: Vec<u8>,
    frame_buf: BytesMut,
    scratch_zlib: Vec<u8>,
}

impl Default for ReusableFramer {
    fn default() -> Self {
        Self::new()
    }
}

impl ReusableFramer {
    pub fn new() -> Self {
        Self::with_level(Compression::fast())
    }

    pub fn with_level(level: Compression) -> Self {
        Self {
            compression_threshold: None,
            max_frame_len: DEFAULT_MAX_FRAME_LEN,
            max_uncompressed_len: DEFAULT_MAX_UNCOMPRESSED_LEN,
            compress: flate2::Compress::new(level, true),
            scratch_uncompressed: Vec::new(),
            scratch_compressed: Vec::new(),
            frame_buf: BytesMut::new(),
            scratch_zlib: Vec::with_capacity(32 * 1024),
        }
    }

    #[inline]
    pub const fn compression_threshold(&self) -> Option<usize> {
        self.compression_threshold
    }

    #[inline]
    pub fn set_compression_threshold(&mut self, threshold: Option<usize>) {
        self.compression_threshold = threshold;
    }

    #[inline]
    pub fn set_max_frame_len(&mut self, max_frame_len: usize) {
        self.max_frame_len = max_frame_len.clamp(1, MAX_VARINT21_FRAME_LEN);
    }

    #[inline]
    pub fn set_max_uncompressed_len(&mut self, max_uncompressed_len: usize) {
        self.max_uncompressed_len = max_uncompressed_len;
    }

    fn uses_compression(&self, packet_id: i32, payload_len: usize) -> bool {
        self.compression_threshold
            .is_some_and(|threshold| varint_len(packet_id).saturating_add(payload_len) >= threshold)
    }

    // Reuse the established uncompressed framing path. This stack-only
    // settings value is used only when the compression predicate is false.
    fn uncompressed_framer(&self) -> PacketFramer<Flate2Compressor> {
        PacketFramer {
            compression_threshold: self.compression_threshold,
            max_frame_len: self.max_frame_len,
            max_uncompressed_len: self.max_uncompressed_len,
            compressor: Flate2Compressor::fast(),
            trusted_encoder: true,
        }
    }

    /// Encode a typed packet, appending a complete frame or leaving the
    /// existing output bytes untouched on error.
    pub fn encode_packet<P: ClientboundPacket>(
        &mut self,
        packet: &P,
        out: &mut BytesMut,
    ) -> ProtocolResult<()> {
        let start = out.len();
        let id_len = varint_len(P::PACKET_ID);
        let compression_header = usize::from(self.compression_threshold.is_some());
        let header_reserve = 3 + compression_header + id_len;
        let body_reserve = self.compression_threshold.unwrap_or(64).clamp(64, 256);
        out.reserve(header_reserve + body_reserve);
        out.resize(start + header_reserve, 0);
        let mut payload = out.split_off(start + header_reserve);
        let result = packet.encode(&mut payload).and_then(|()| {
            if self.uses_compression(P::PACKET_ID, payload.len()) {
                out.truncate(start);
                self.encode_parts(P::PACKET_ID, &payload, out)
            } else {
                self.uncompressed_framer()
                    .finish_encoded_packet(P::PACKET_ID, payload, out, start, header_reserve)
            }
        });
        if result.is_err() {
            out.truncate(start);
        }
        result
    }

    pub fn encode_to_encoded<P: ClientboundPacket>(
        &mut self,
        packet: &P,
    ) -> ProtocolResult<EncodedPacket> {
        self.encode_standalone(|owner, out| owner.encode_packet(packet, out))
    }

    /// Reuse the same actual encoder and preserve its immutable packet proof.
    pub fn encode_tagged<P: ClientboundPacket>(&mut self, packet: &P) -> ProtocolResult<TaggedPacket> {
        let encoded = self.encode_to_encoded(packet)?;
        let meta = (self.max_uncompressed_len == DEFAULT_MAX_UNCOMPRESSED_LEN)
            .then_some(PacketMeta { packet_id: P::PACKET_ID,
                compression_threshold: self.compression_threshold, max_frame_bytes: self.max_frame_len });
        Ok(TaggedPacket { packet: encoded, meta })
    }

    /// Frame a pre-encoded raw packet with the same append/error semantics.
    pub fn encode_raw(&mut self, raw: &RawPacket, out: &mut BytesMut) -> ProtocolResult<()> {
        self.encode_parts(raw.id, &raw.payload, out)
    }

    pub fn encode_raw_to_encoded(&mut self, raw: &RawPacket) -> ProtocolResult<EncodedPacket> {
        self.encode_standalone(|owner, out| owner.encode_raw(raw, out))
    }

    fn encode_standalone(
        &mut self,
        encode: impl FnOnce(&mut Self, &mut BytesMut) -> ProtocolResult<()>,
    ) -> ProtocolResult<EncodedPacket> {
        let mut frame = std::mem::take(&mut self.frame_buf);
        frame.clear();
        let result = encode(self, &mut frame).map(|()| EncodedPacket(frame.split().freeze()));
        self.frame_buf = frame;
        result
    }

    fn encode_parts(&mut self, packet_id: i32, payload: &[u8], out: &mut BytesMut) -> ProtocolResult<()> {
        if !self.uses_compression(packet_id, payload.len()) {
            return self.uncompressed_framer().encode_raw_with_scratch(
                packet_id, payload, out, &mut self.scratch_uncompressed, &mut self.scratch_compressed,
            );
        }
        if packet_id < 0 {
            return Err(ProtocolError::InvalidDiscriminant { kind: "packet_id", value: packet_id });
        }
        let max_frame = self.max_frame_len.min(MAX_VARINT21_FRAME_LEN);
        let uncompressed_len = varint_len(packet_id).checked_add(payload.len())
            .ok_or(ProtocolError::FrameTooLarge { len: usize::MAX, max: max_frame })?;
        let data_len = i32::try_from(uncompressed_len)
            .map_err(|_| ProtocolError::FrameTooLarge { len: uncompressed_len, max: max_frame })?;
        if uncompressed_len > self.max_uncompressed_len {
            return Err(ProtocolError::FrameTooLarge {
                len: uncompressed_len, max: self.max_uncompressed_len,
            });
        }

        self.scratch_uncompressed.clear();
        self.scratch_uncompressed.reserve(uncompressed_len);
        let (id_bytes, id_len) = encode_varint_stack(packet_id);
        self.scratch_uncompressed.extend_from_slice(&id_bytes[..id_len]);
        self.scratch_uncompressed.extend_from_slice(payload);
        self.compress_prepared()?;

        let frame_len = varint_len(data_len).checked_add(self.scratch_compressed.len())
            .ok_or(ProtocolError::FrameTooLarge { len: usize::MAX, max: max_frame })?;
        if frame_len > max_frame {
            return Err(ProtocolError::FrameTooLarge { len: frame_len, max: max_frame });
        }
        out.reserve(varint_len(frame_len as i32) + frame_len);
        write_varint(frame_len as i32, out);
        write_varint(data_len, out);
        out.extend_from_slice(&self.scratch_compressed);
        Ok(())
    }

    // Match the pinned flate2 ZlibEncoder writer's fixed 32 KiB output
    // window and None-write / Finish-empty sequence. In particular, stored
    // blocks at level zero depend on output space and flush mode.
    fn compress_prepared(&mut self) -> ProtocolResult<()> {
        self.compress.reset();
        self.scratch_compressed.clear();
        let mut consumed = 0;
        while consumed < self.scratch_uncompressed.len() {
            self.scratch_zlib.clear();
            let status = self.compress.compress_vec(
                &self.scratch_uncompressed[consumed..], &mut self.scratch_zlib,
                flate2::FlushCompress::None,
            ).map_err(|error| ProtocolError::Compression(error.to_string()))?;
            let next = self.compress.total_in() as usize;
            if status == Status::StreamEnd || (next == consumed && self.scratch_zlib.is_empty()) {
                return Err(ProtocolError::Compression("zlib write made no progress or ended before finish".into()));
            }
            self.scratch_compressed.extend_from_slice(&self.scratch_zlib);
            consumed = next;
        }
        loop {
            self.scratch_zlib.clear();
            let status = self.compress.compress_vec(
                &[], &mut self.scratch_zlib, flate2::FlushCompress::Finish,
            ).map_err(|error| ProtocolError::Compression(error.to_string()))?;
            self.scratch_compressed.extend_from_slice(&self.scratch_zlib);
            if status == Status::StreamEnd {
                return Ok(());
            }
            if self.scratch_zlib.is_empty() {
                return Err(ProtocolError::Compression("zlib finish made no progress".into()));
            }
        }
    }
}

fn peek_compressed_packet_id(input: &[u8], data_len: usize) -> ProtocolResult<i32> {
    let mut decoder = Decompress::new(true);
    let mut prefix = [0u8; 16];
    // Request at most five bytes from the inflater: the largest packet ID.
    // Also do not read beyond the declared uncompressed length.
    let limit = data_len.min(5);
    let mut consumed = 0;
    let mut written = 0;
    loop {
        let status = decoder.decompress(&input[consumed..], &mut prefix[written..limit], FlushDecompress::None)
            .map_err(|error| ProtocolError::Compression(error.to_string()))?;
        let next_consumed = decoder.total_in() as usize;
        let next_written = decoder.total_out() as usize;
        if status == Status::StreamEnd && next_written != data_len {
            return Err(ProtocolError::Compression(format!(
                "decompressed size mismatch: expected {data_len}, got {next_written}"
            )));
        }
        if let Some((id, _)) = peek_varint(&prefix[..next_written])? {
            return Ok(id);
        }
        if next_written == limit || status == Status::StreamEnd
            || (next_consumed == consumed && next_written == written)
        {
            // Incomplete ID, exhausted input, or no forward progress.
            return Err(ProtocolError::UnexpectedEof { needed: 1, remaining: 0 });
        }
        consumed = next_consumed;
        written = next_written;
    }
}

fn decode_uncompressed_packet(frame: Bytes) -> ProtocolResult<RawPacket> {
    let mut cursor: &[u8] = &frame;
    let packet_id = read_varint(&mut cursor)?;
    let consumed = frame.len() - cursor.len();
    let payload = frame.slice(consumed..);
    Ok(RawPacket {
        id: packet_id,
        payload,
    })
}

// ---------------------------------------------------------------------------
// AES-128-CFB8 Stream Cipher (zero per-packet heap allocation)
// ---------------------------------------------------------------------------

type Aes128Cfb8Enc = cfb8::Encryptor<Aes128>;
type Aes128Cfb8Dec = cfb8::Decryptor<Aes128>;

/// Outbound half of the Minecraft AES-128-CFB8 stream cipher.
pub struct PacketEncryptor {
    inner: Aes128Cfb8Enc,
}

impl PacketEncryptor {
    /// Initializes AES-128-CFB8 using the 16-byte shared secret as both key and IV.
    pub fn new(shared_secret: &[u8; 16]) -> Self {
        Self {
            inner: Aes128Cfb8Enc::new(shared_secret.into(), shared_secret.into()),
        }
    }

    /// Encrypts `data` in-place, preserving CFB8 shift-register state across packets.
    #[inline]
    pub fn encrypt_in_place(&mut self, data: &mut [u8]) {
        for byte in data.iter_mut() {
            self.inner
                .encrypt_block_mut(std::array::from_mut(byte).into());
        }
    }

    /// Encrypts `plaintext` into a caller-provided reusable `scratch` buffer.
    ///
    /// Clears `scratch` while preserving its capacity, causing **zero heap allocations**
    /// once `scratch` has reached steady-state capacity.
    #[inline]
    pub fn encrypt_into<'a>(&mut self, plaintext: &[u8], scratch: &'a mut Vec<u8>) -> &'a [u8] {
        scratch.clear();
        scratch.extend_from_slice(plaintext);
        self.encrypt_in_place(scratch.as_mut_slice());
        scratch.as_slice()
    }

    /// Appends `plaintext` to `scratch` and encrypts only the newly appended region in-place.
    ///
    /// Ideal for batching multiple shared `EncodedPacket` (`Bytes`) buffers into a single
    /// encrypted outbound flush buffer per tick with zero per-packet heap allocations.
    #[inline]
    pub fn encrypt_append(&mut self, plaintext: &[u8], scratch: &mut Vec<u8>) {
        let start = scratch.len();
        scratch.extend_from_slice(plaintext);
        self.encrypt_in_place(&mut scratch[start..]);
    }
}

/// Inbound half of the Minecraft AES-128-CFB8 stream cipher.
pub struct PacketDecryptor {
    inner: Aes128Cfb8Dec,
}

impl PacketDecryptor {
    /// Initializes AES-128-CFB8 using the 16-byte shared secret as both key and IV.
    pub fn new(shared_secret: &[u8; 16]) -> Self {
        Self {
            inner: Aes128Cfb8Dec::new(shared_secret.into(), shared_secret.into()),
        }
    }

    /// Decrypts `data` in-place, preserving CFB8 shift-register state across packets.
    #[inline]
    pub fn decrypt_in_place(&mut self, data: &mut [u8]) {
        for byte in data.iter_mut() {
            self.inner
                .decrypt_block_mut(std::array::from_mut(byte).into());
        }
    }

    /// Decrypts `ciphertext` into a caller-provided reusable `scratch` buffer with
    /// zero per-packet allocations once capacity is warmed up.
    #[inline]
    pub fn decrypt_into<'a>(&mut self, ciphertext: &[u8], scratch: &'a mut Vec<u8>) -> &'a [u8] {
        scratch.clear();
        scratch.extend_from_slice(ciphertext);
        self.decrypt_in_place(scratch.as_mut_slice());
        scratch.as_slice()
    }
}

/// Paired AES-128-CFB8 stream cipher supporting both unified use and `.split()`
/// for separate Tokio reader/writer tasks.
pub struct StreamCipher {
    encryptor: PacketEncryptor,
    decryptor: PacketDecryptor,
}

impl StreamCipher {
    /// Creates an AES-128-CFB8 encryptor/decryptor pair from the 16-byte shared secret.
    pub fn new(shared_secret: &[u8; 16]) -> Self {
        Self {
            encryptor: PacketEncryptor::new(shared_secret),
            decryptor: PacketDecryptor::new(shared_secret),
        }
    }

    /// Splits into independent owned encryptor (writer task) and decryptor (reader task).
    #[inline]
    pub fn split(self) -> (PacketEncryptor, PacketDecryptor) {
        (self.encryptor, self.decryptor)
    }

    #[inline]
    pub fn encrypt_in_place(&mut self, data: &mut [u8]) {
        self.encryptor.encrypt_in_place(data);
    }

    #[inline]
    pub fn encrypt_into<'a>(&mut self, plaintext: &[u8], scratch: &'a mut Vec<u8>) -> &'a [u8] {
        self.encryptor.encrypt_into(plaintext, scratch)
    }

    #[inline]
    pub fn encrypt_append(&mut self, plaintext: &[u8], scratch: &mut Vec<u8>) {
        self.encryptor.encrypt_append(plaintext, scratch);
    }

    #[inline]
    pub fn decrypt_in_place(&mut self, data: &mut [u8]) {
        self.decryptor.decrypt_in_place(data);
    }

    #[inline]
    pub fn decrypt_into<'a>(&mut self, ciphertext: &[u8], scratch: &'a mut Vec<u8>) -> &'a [u8] {
        self.decryptor.decrypt_into(ciphertext, scratch)
    }
}
