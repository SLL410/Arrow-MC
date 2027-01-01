use super::*;

/// Pluggable zlib compressor trait so high-throughput backends (e.g. `libdeflater`)
/// can replace `flate2` without changing framing or runtime callers.
pub trait Compressor: Send + Sync {
    /// Compresses `input` into `out` (appending to `out` after caller clears it).
    fn compress(&self, input: &[u8], out: &mut Vec<u8>) -> ProtocolResult<()>;

    /// Decompresses `input` into `out`, enforcing exact `expected_len` to defend against zip bombs.
    fn decompress(
        &self,
        input: &[u8],
        expected_len: usize,
        out: &mut Vec<u8>,
    ) -> ProtocolResult<()>;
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

    fn decompress(
        &self,
        input: &[u8],
        expected_len: usize,
        out: &mut Vec<u8>,
    ) -> ProtocolResult<()> {
        out.clear();
        let decoder = ZlibDecoder::new(input);
        // Cap read to expected_len + 1 to detect oversized zip-bomb payloads safely.
        let mut limited = decoder.take((expected_len as u64).saturating_add(1));
        // Grow the output only for bytes the decoder actually yielded.
        // A short stream with a large claimed length never reserves that length.
        let mut scratch = [0_u8; 8192];
        loop {
            match limited.read(&mut scratch) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&scratch[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(ProtocolError::Compression(e.to_string())),
            }
        }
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
