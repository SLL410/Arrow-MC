use super::*;

// ---------------------------------------------------------------------------

/// Stateful framing & compression codec for Minecraft protocol streams.
#[derive(Debug, Clone)]
pub struct PacketFramer<C: Compressor = Flate2Compressor> {
    pub(super) compression_threshold: Option<usize>,
    pub(super) max_frame_len: usize,
    pub(super) max_uncompressed_len: usize,
    pub(super) compressor: C,
    // Only the built-in constructor can establish encoder provenance.
    pub(super) trusted_encoder: bool,
}

impl PacketFramer<Flate2Compressor> {
    /// Creates a framer with compression disabled and default `Flate2Compressor`.
    pub fn new() -> Self {
        Self {
            trusted_encoder: true,
            ..Self::with_compressor(Flate2Compressor::fast())
        }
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

    pub(super) fn finish_encoded_packet(
        &self,
        packet_id: i32,
        payload: BytesMut,
        out: &mut BytesMut,
        start: usize,
        header_reserve: usize,
    ) -> ProtocolResult<()> {
        let max_frame = self.max_frame_len.min(MAX_VARINT21_FRAME_LEN);
        if packet_id < 0 {
            return Err(ProtocolError::InvalidDiscriminant {
                kind: "packet_id",
                value: packet_id,
            });
        }
        let uncompressed_len = varint_len(packet_id).checked_add(payload.len()).ok_or(
            ProtocolError::FrameTooLarge {
                len: usize::MAX,
                max: max_frame,
            },
        )?;
        if self
            .compression_threshold
            .is_some_and(|threshold| uncompressed_len >= threshold)
        {
            // Keep the existing compressed encoder, limits and exact bytes.
            out.truncate(start);
            return self.encode_raw(packet_id, &payload, out);
        }

        let compression_header = usize::from(self.compression_threshold.is_some());
        let frame_len = uncompressed_len.checked_add(compression_header).ok_or(
            ProtocolError::FrameTooLarge {
                len: usize::MAX,
                max: max_frame,
            },
        )?;
        if frame_len > max_frame {
            return Err(ProtocolError::FrameTooLarge {
                len: frame_len,
                max: max_frame,
            });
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
    pub fn encode_to_encoded<P: ClientboundPacket>(
        &self,
        packet: &P,
    ) -> ProtocolResult<EncodedPacket> {
        let mut out = BytesMut::new();
        self.encode_packet(packet, &mut out)?;
        Ok(EncodedPacket(out.freeze()))
    }

    /// Encode once; custom compressors and non-default decompression limits
    /// never mint a proof that could bypass the receiver's original checks.
    pub fn encode_tagged<P: ClientboundPacket>(&self, packet: &P) -> ProtocolResult<TaggedPacket> {
        let encoded = self.encode_to_encoded(packet)?;
        let meta = (self.trusted_encoder
            && self.max_uncompressed_len == DEFAULT_MAX_UNCOMPRESSED_LEN)
            .then_some(PacketMeta {
                packet_id: P::PACKET_ID,
                compression_threshold: self.compression_threshold,
                max_frame_bytes: self.max_frame_len,
            });
        Ok(TaggedPacket {
            packet: encoded,
            meta,
        })
    }

    /// Verify arbitrary immutable wire bytes, not encoder origin. The full
    /// standard zlib stream (including checksum and exact input/output size)
    /// is validated once before a built-in/default-profile proof is minted.
    /// This is framing validation, not a typed packet-body decoder.
    pub fn verify_tagged(&self, packet: EncodedPacket) -> ProtocolResult<TaggedPacket> {
        let packet_id =
            self.single_frame_packet_id(packet.as_bytes(), verify_compressed_packet_id)?;
        let meta = (self.trusted_encoder
            && self.max_uncompressed_len == DEFAULT_MAX_UNCOMPRESSED_LEN)
            .then_some(PacketMeta {
                packet_id,
                compression_threshold: self.compression_threshold,
                max_frame_bytes: self.max_frame_len,
            });
        Ok(TaggedPacket { packet, meta })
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
        let uncompressed_len =
            id_len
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
        self.single_frame_packet_id(frame, peek_compressed_packet_id)
    }

    // Common exact wire envelope checks. Only the compressed-ID reader
    // differs: the existing trusted-outbound peek is prefix-only, while
    // verify_tagged uses the full bounded standard-zlib validator.
    fn single_frame_packet_id(
        &self,
        frame: &[u8],
        compressed_id: impl FnOnce(&[u8], usize) -> ProtocolResult<i32>,
    ) -> ProtocolResult<i32> {
        let Some((raw_len, header_len)) = peek_varint(frame)? else {
            if frame.len() >= 3 {
                return Err(ProtocolError::VarIntTooLong);
            }
            return Err(ProtocolError::UnexpectedEof {
                needed: 1,
                remaining: 0,
            });
        };
        if raw_len < 0 {
            return Err(ProtocolError::NegativeLength(raw_len));
        }
        let frame_len = raw_len as usize;
        let max_frame = self.max_frame_len.min(MAX_VARINT21_FRAME_LEN);
        if frame_len > max_frame {
            return Err(ProtocolError::FrameTooLarge {
                len: frame_len,
                max: max_frame,
            });
        }
        if header_len > 3 {
            return Err(ProtocolError::VarIntTooLong);
        }
        let remaining = &frame[header_len..];
        if remaining.len() < frame_len {
            return Err(ProtocolError::UnexpectedEof {
                needed: frame_len,
                remaining: remaining.len(),
            });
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
                    compressed_id(body, data_len)?
                }
            }
        };
        if packet_id < 0 {
            return Err(ProtocolError::InvalidDiscriminant {
                kind: "packet_id",
                value: packet_id,
            });
        }
        if !trailing.is_empty() {
            return Err(ProtocolError::TrailingBytes {
                packet_id,
                remaining: trailing.len(),
            });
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
            if src.len() >= 3
                && (src[0] & 0x80) != 0
                && (src[1] & 0x80) != 0
                && (src[2] & 0x80) != 0
            {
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
        let total_needed =
            header_len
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
                    // The peer's declared length is only a validation bound.
                    // Allocate output as the decoder actually produces it.
                    let mut decompressed = Vec::new();
                    self.compressor
                        .decompress(cursor, data_len, &mut decompressed)?;
                    decode_uncompressed_packet(Bytes::from(decompressed)).map(Some)
                }
            }
        }
    }
}

/// Verify one complete zlib stream without allocating its declared payload.
/// The pluggable compressor contract is zlib; validation is independent of
/// a caller-supplied compressor, which can never mint trusted metadata.
fn verify_compressed_packet_id(input: &[u8], data_len: usize) -> ProtocolResult<i32> {
    let mut decoder = Decompress::new(true);
    let mut scratch = [0u8; 8192];
    let mut prefix = [0u8; 5];
    let (mut consumed, mut written) = (0usize, 0usize);
    loop {
        // Leave room for one extra byte to detect a declared-length lie,
        // even after all expected output has already been produced.
        let limit = (data_len - written).saturating_add(1).min(scratch.len());
        let status = decoder
            .decompress(
                &input[consumed..],
                &mut scratch[..limit],
                FlushDecompress::None,
            )
            .map_err(|error| ProtocolError::Compression(error.to_string()))?;
        let next_consumed = usize::try_from(decoder.total_in())
            .map_err(|_| ProtocolError::Compression("compressed input counter overflow".into()))?;
        let next_written = usize::try_from(decoder.total_out()).map_err(|_| {
            ProtocolError::Compression("decompressed output counter overflow".into())
        })?;
        if next_consumed < consumed
            || next_consumed > input.len()
            || next_written < written
            || next_written - written > limit
            || next_written > data_len
        {
            return Err(ProtocolError::Compression(
                "invalid zlib progress or declared output length".into(),
            ));
        }
        let prefix_start = written.min(prefix.len());
        let prefix_end = next_written.min(prefix.len());
        prefix[prefix_start..prefix_end].copy_from_slice(&scratch[..prefix_end - prefix_start]);
        if status == Status::StreamEnd {
            // StreamEnd includes zlib's checksum; additionally reject
            // trailing/concatenated streams and every declared-size mismatch.
            if next_consumed != input.len() || next_written != data_len {
                return Err(ProtocolError::Compression(format!(
                    "zlib size/consumption mismatch: expected {data_len} output and {} input, got {next_written} and {next_consumed}",
                    input.len(),
                )));
            }
            let mut id_bytes = &prefix[..prefix_end];
            return read_varint(&mut id_bytes);
        }
        if next_consumed == consumed && next_written == written {
            return Err(ProtocolError::Compression(
                "incomplete zlib stream or no progress".into(),
            ));
        }
        consumed = next_consumed;
        written = next_written;
    }
}

// ---------------------------------------------------------------------------
// ReusableFramer (single-owner outbound codec)
// ---------------------------------------------------------------------------
