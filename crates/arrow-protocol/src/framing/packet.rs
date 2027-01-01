use super::*;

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
    pub(super) packet_id: i32,
    pub(super) compression_threshold: Option<usize>,
    pub(super) max_frame_bytes: usize,
}

impl PacketMeta {
    pub fn packet_id(&self) -> i32 {
        self.packet_id
    }
    pub fn compression_threshold(&self) -> Option<usize> {
        self.compression_threshold
    }
    pub fn max_frame_bytes(&self) -> usize {
        self.max_frame_bytes
    }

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
    pub(super) packet: EncodedPacket,
    pub(super) meta: Option<PacketMeta>,
}

impl TaggedPacket {
    pub fn packet(&self) -> &EncodedPacket {
        &self.packet
    }
    pub fn into_packet(self) -> EncodedPacket {
        self.packet
    }
    pub fn as_bytes(&self) -> &[u8] {
        self.packet.as_bytes()
    }
    pub fn len(&self) -> usize {
        self.packet.len()
    }
    pub fn is_empty(&self) -> bool {
        self.packet.is_empty()
    }
    pub fn verified_meta(&self) -> Option<PacketMeta> {
        self.meta
    }
}

// ---------------------------------------------------------------------------
// Pluggable Compressor trait + default flate2 backend
// ---------------------------------------------------------------------------
