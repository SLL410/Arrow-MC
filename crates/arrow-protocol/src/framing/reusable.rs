use super::*;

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
                self.uncompressed_framer().finish_encoded_packet(
                    P::PACKET_ID,
                    payload,
                    out,
                    start,
                    header_reserve,
                )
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
    pub fn encode_tagged<P: ClientboundPacket>(
        &mut self,
        packet: &P,
    ) -> ProtocolResult<TaggedPacket> {
        let encoded = self.encode_to_encoded(packet)?;
        let meta =
            (self.max_uncompressed_len == DEFAULT_MAX_UNCOMPRESSED_LEN).then_some(PacketMeta {
                packet_id: P::PACKET_ID,
                compression_threshold: self.compression_threshold,
                max_frame_bytes: self.max_frame_len,
            });
        Ok(TaggedPacket {
            packet: encoded,
            meta,
        })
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

    fn encode_parts(
        &mut self,
        packet_id: i32,
        payload: &[u8],
        out: &mut BytesMut,
    ) -> ProtocolResult<()> {
        if !self.uses_compression(packet_id, payload.len()) {
            return self.uncompressed_framer().encode_raw_with_scratch(
                packet_id,
                payload,
                out,
                &mut self.scratch_uncompressed,
                &mut self.scratch_compressed,
            );
        }
        if packet_id < 0 {
            return Err(ProtocolError::InvalidDiscriminant {
                kind: "packet_id",
                value: packet_id,
            });
        }
        let max_frame = self.max_frame_len.min(MAX_VARINT21_FRAME_LEN);
        let uncompressed_len = varint_len(packet_id).checked_add(payload.len()).ok_or(
            ProtocolError::FrameTooLarge {
                len: usize::MAX,
                max: max_frame,
            },
        )?;
        let data_len =
            i32::try_from(uncompressed_len).map_err(|_| ProtocolError::FrameTooLarge {
                len: uncompressed_len,
                max: max_frame,
            })?;
        if uncompressed_len > self.max_uncompressed_len {
            return Err(ProtocolError::FrameTooLarge {
                len: uncompressed_len,
                max: self.max_uncompressed_len,
            });
        }

        self.scratch_uncompressed.clear();
        self.scratch_uncompressed.reserve(uncompressed_len);
        let (id_bytes, id_len) = encode_varint_stack(packet_id);
        self.scratch_uncompressed
            .extend_from_slice(&id_bytes[..id_len]);
        self.scratch_uncompressed.extend_from_slice(payload);
        self.compress_prepared()?;

        let frame_len = varint_len(data_len)
            .checked_add(self.scratch_compressed.len())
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
            let status = self
                .compress
                .compress_vec(
                    &self.scratch_uncompressed[consumed..],
                    &mut self.scratch_zlib,
                    flate2::FlushCompress::None,
                )
                .map_err(|error| ProtocolError::Compression(error.to_string()))?;
            let next = self.compress.total_in() as usize;
            if status == Status::StreamEnd || (next == consumed && self.scratch_zlib.is_empty()) {
                return Err(ProtocolError::Compression(
                    "zlib write made no progress or ended before finish".into(),
                ));
            }
            self.scratch_compressed
                .extend_from_slice(&self.scratch_zlib);
            consumed = next;
        }
        loop {
            self.scratch_zlib.clear();
            let status = self
                .compress
                .compress_vec(&[], &mut self.scratch_zlib, flate2::FlushCompress::Finish)
                .map_err(|error| ProtocolError::Compression(error.to_string()))?;
            self.scratch_compressed
                .extend_from_slice(&self.scratch_zlib);
            if status == Status::StreamEnd {
                return Ok(());
            }
            if self.scratch_zlib.is_empty() {
                return Err(ProtocolError::Compression(
                    "zlib finish made no progress".into(),
                ));
            }
        }
    }
}

pub(super) fn peek_compressed_packet_id(input: &[u8], data_len: usize) -> ProtocolResult<i32> {
    let mut decoder = Decompress::new(true);
    let mut prefix = [0u8; 16];
    // Request at most five bytes from the inflater: the largest packet ID.
    // Also do not read beyond the declared uncompressed length.
    let limit = data_len.min(5);
    let mut consumed = 0;
    let mut written = 0;
    loop {
        let status = decoder
            .decompress(
                &input[consumed..],
                &mut prefix[written..limit],
                FlushDecompress::None,
            )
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
        if next_written == limit
            || status == Status::StreamEnd
            || (next_consumed == consumed && next_written == written)
        {
            // Incomplete ID, exhausted input, or no forward progress.
            return Err(ProtocolError::UnexpectedEof {
                needed: 1,
                remaining: 0,
            });
        }
        consumed = next_consumed;
        written = next_written;
    }
}

pub(super) fn decode_uncompressed_packet(frame: Bytes) -> ProtocolResult<RawPacket> {
    let mut cursor: &[u8] = &frame;
    let packet_id = read_varint(&mut cursor)?;
    let consumed = frame.len() - cursor.len();
    let payload = frame.slice(consumed..);
    Ok(RawPacket {
        id: packet_id,
        payload,
    })
}
