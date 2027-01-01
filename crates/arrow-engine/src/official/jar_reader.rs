//! Bounded, read-only ZIP central directory parser for the pinned official JAR.
use super::{OfficialError, invalid};
use flate2::read::DeflateDecoder;
use std::{collections::BTreeMap, io::Read};

struct Entry {
    offset: usize,
    compressed: usize,
    uncompressed: usize,
    method: u16,
    flags: u16,
}

pub(super) struct Jar<'a> {
    bytes: &'a [u8],
    entries: BTreeMap<String, Entry>,
    central_start: usize,
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, OfficialError> {
    let raw = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| invalid("truncated ZIP u16"))?;
    Ok(u16::from_le_bytes([raw[0], raw[1]]))
}
fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, OfficialError> {
    let raw = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| invalid("truncated ZIP u32"))?;
    Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}
fn span(bytes: &[u8], start: usize, len: usize) -> Result<&[u8], OfficialError> {
    let end = start
        .checked_add(len)
        .ok_or_else(|| invalid("ZIP offset overflow"))?;
    bytes
        .get(start..end)
        .ok_or_else(|| invalid("truncated ZIP span"))
}

impl<'a> Jar<'a> {
    pub(super) fn parse(bytes: &'a [u8]) -> Result<Self, OfficialError> {
        let eocd = (bytes.len().saturating_sub(65_557)..bytes.len().saturating_sub(21))
            .rev()
            .find(|&i| {
                bytes.get(i..i + 4) == Some(b"PK\x05\x06")
                    && u16_at(bytes, i + 20).is_ok_and(|n| i + 22 + usize::from(n) == bytes.len())
            })
            .ok_or_else(|| invalid("ZIP EOCD not found"))?;
        let count = usize::from(u16_at(bytes, eocd + 10)?);
        if u16_at(bytes, eocd + 4)? != 0
            || u16_at(bytes, eocd + 6)? != 0
            || usize::from(u16_at(bytes, eocd + 8)?) != count
            || count == 0xffff
        {
            return Err(invalid("multi-disk/ZIP64 archive unsupported"));
        }
        let central_start = u32_at(bytes, eocd + 16)? as usize;
        let directory_len = u32_at(bytes, eocd + 12)? as usize;
        if central_start.checked_add(directory_len) != Some(eocd) {
            return Err(invalid("invalid ZIP central directory bounds"));
        }
        let mut cursor = central_start;
        let mut entries = BTreeMap::new();
        for _ in 0..count {
            let header = span(bytes, cursor, 46)?;
            if &header[..4] != b"PK\x01\x02" {
                return Err(invalid("invalid ZIP central header"));
            }
            let flags = u16_at(header, 8)?;
            let method = u16_at(header, 10)?;
            let compressed = u32_at(header, 20)? as usize;
            let uncompressed = u32_at(header, 24)? as usize;
            let name_len = usize::from(u16_at(header, 28)?);
            let extra_len = usize::from(u16_at(header, 30)?);
            let comment_len = usize::from(u16_at(header, 32)?);
            let offset = u32_at(header, 42)? as usize;
            if flags & 1 != 0
                || u16_at(header, 34)? != 0
                || offset >= central_start
                || !matches!(method, 0 | 8)
                || compressed == u32::MAX as usize
                || uncompressed == u32::MAX as usize
            {
                return Err(invalid("unsupported ZIP entry"));
            }
            let name = std::str::from_utf8(span(bytes, cursor + 46, name_len)?)
                .map_err(|e| invalid(format!("invalid ZIP entry name: {e}")))?;
            cursor = cursor
                .checked_add(46 + name_len + extra_len + comment_len)
                .ok_or_else(|| invalid("ZIP directory overflow"))?;
            if cursor > eocd || name.is_empty() {
                return Err(invalid("invalid ZIP central entry bounds/name"));
            }
            if entries
                .insert(
                    name.to_owned(),
                    Entry {
                        offset,
                        compressed,
                        uncompressed,
                        method,
                        flags,
                    },
                )
                .is_some()
            {
                return Err(invalid(format!("duplicate ZIP entry: {name}")));
            }
        }
        if cursor != eocd {
            return Err(invalid("ZIP central directory length mismatch"));
        }
        Ok(Self {
            bytes,
            entries,
            central_start,
        })
    }

    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    pub(super) fn read(&self, name: &str, limit: usize) -> Result<Vec<u8>, OfficialError> {
        let entry = self
            .entries
            .get(name)
            .ok_or_else(|| invalid(format!("missing JAR entry {name}")))?;
        if entry.uncompressed > limit {
            return Err(invalid(format!("JAR entry exceeds bound: {name}")));
        }
        let local = span(self.bytes, entry.offset, 30)?;
        if &local[..4] != b"PK\x03\x04"
            || u16_at(local, 6)? != entry.flags
            || u16_at(local, 8)? != entry.method
        {
            return Err(invalid(format!("local/central ZIP mismatch: {name}")));
        }
        let name_len = usize::from(u16_at(local, 26)?);
        let extra_len = usize::from(u16_at(local, 28)?);
        if span(self.bytes, entry.offset + 30, name_len)? != name.as_bytes() {
            return Err(invalid(format!("local ZIP name mismatch: {name}")));
        }
        let start = entry.offset + 30 + name_len + extra_len;
        if start
            .checked_add(entry.compressed)
            .is_none_or(|end| end > self.central_start)
        {
            return Err(invalid(format!(
                "ZIP data crosses central directory: {name}"
            )));
        }
        let compressed = span(self.bytes, start, entry.compressed)?;
        let data = match entry.method {
            0 => compressed.to_vec(),
            8 => {
                let mut output = Vec::with_capacity(entry.uncompressed);
                DeflateDecoder::new(compressed)
                    .take(entry.uncompressed as u64 + 1)
                    .read_to_end(&mut output)
                    .map_err(|e| invalid(format!("invalid deflate stream {name}: {e}")))?;
                output
            }
            _ => return Err(invalid("unsupported ZIP compression")),
        };
        if data.len() != entry.uncompressed {
            return Err(invalid(format!("ZIP uncompressed size mismatch: {name}")));
        }
        Ok(data)
    }
}
