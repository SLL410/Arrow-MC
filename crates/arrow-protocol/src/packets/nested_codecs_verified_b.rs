#![forbid(unsafe_code)]
//! Nested protocol-777 wire codecs. read_from consumes one value, not
//! remaining outer packet. Exact static layouts are pinned to the current
//! Java server artifact and registry report. RemoteChatSession validates
//! MC 26.3 wire framing, byte-array caps (512-byte DER key, 4096-byte
//! signature), and ASN.1 DER SEQUENCE structure; pure wire decoding is not
//! cryptographic signature authenticity, session permission, or a native
//! publication receipt.
use crate::types::{
    DEFAULT_MAX_ARRAY_LEN, DEFAULT_MAX_STRING_CHARS, FixedBitSet, Identifier, PacketReader,
    PacketWriter, ProtocolError, ProtocolResult, varint_len,
};
use bytes::BytesMut;
use std::collections::BTreeSet;
use uuid::Uuid;

const MAX_BODY: usize = DEFAULT_MAX_ARRAY_LEN; // LOCAL cap
const MAX_TAGS: usize = 4096;
const MAX_IDS: usize = 65_536;
const MAX_PUBLIC_KEY_DER: usize = 512; // ProfilePublicKey.Data.MAX_KEY_LENGTH
const MAX_KEY_SIGNATURE: usize = 4096; // ProfilePublicKey.Data signature byteArray cap
const MAX_FILTER_WIRE: usize = 64 * 1024;
const CONTENT_UTF16: usize = 256; // SignedMessageBody.Packed <clinit> @0
fn bad(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn cap(n: usize, max: usize) -> ProtocolResult<usize> {
    if n > max || n > i32::MAX as usize {
        Err(ProtocolError::LengthExceedsLimit {
            len: n,
            max: max.min(i32::MAX as usize),
        })
    } else {
        Ok(n)
    }
}
fn sum(a: usize, b: usize) -> ProtocolResult<usize> {
    a.checked_add(b)
        .ok_or_else(|| bad("nested size overflow", -1))
}
fn atomic(
    b: &mut BytesMut,
    f: impl FnOnce(&mut PacketWriter<'_>) -> ProtocolResult<()>,
) -> ProtocolResult<()> {
    let mut tmp = BytesMut::new();
    f(&mut PacketWriter::new(&mut tmp))?;
    cap(tmp.len(), MAX_BODY)?;
    b.extend_from_slice(&tmp);
    Ok(())
}
// These primitive encodings follow the existing Rust helpers/conventions
// supplied in earlier tickets (current helper bodies not attached here).
// Strict canonical ingress is local policy, not proof Java rejects overlong.
fn read_varint(r: &mut PacketReader<'_>) -> ProtocolResult<i32> {
    let mut x = 0u32;
    for i in 0..5usize {
        let b = r.read_u8()?;
        if i == 4 && b & 0xf0 != 0 {
            return Err(bad("nested VarInt overflow", i32::from(b)));
        }
        x |= u32::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            let x = x as i32;
            if varint_len(x) != i + 1 {
                return Err(bad("nested noncanonical VarInt", x));
            }
            return Ok(x);
        }
    }
    Err(bad("nested VarInt length", 5))
}
fn read_bool(r: &mut PacketReader<'_>) -> ProtocolResult<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        x => Err(bad("nested boolean", i32::from(x))),
    }
}
fn utf(s: &str, max: usize) -> ProtocolResult<()> {
    cap(s.len(), max.saturating_mul(3))?;
    cap(s.encode_utf16().count(), max)?;
    Ok(())
}
fn read_utf(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<String> {
    let n = read_varint(r)?;
    if n < 0 {
        return Err(ProtocolError::NegativeLength(n));
    }
    let n = cap(n as usize, max.saturating_mul(3))?;
    let s = std::str::from_utf8(r.read_bytes(n)?).map_err(|_| bad("nested UTF-8", -1))?;
    utf(s, max)?;
    Ok(s.to_owned())
}
fn write_utf(w: &mut PacketWriter<'_>, s: &str, max: usize) -> ProtocolResult<()> {
    utf(s, max)?;
    w.write_string(s, max)
}
fn identifier_bound(k: &Identifier) -> ProtocolResult<()> {
    utf(k.as_str(), DEFAULT_MAX_STRING_CHARS)
}
fn check_nonnegative(n: i32, kind: &'static str) -> ProtocolResult<i32> {
    if n < 0 { Err(bad(kind, n)) } else { Ok(n) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecipeBookTypeSettingsWire {
    pub first: bool,
    pub second: bool,
}
impl RecipeBookTypeSettingsWire {
    // TypeSettings <clinit> @52 BOOL/@60 BOOL/@73 composite and map codec
    // GUI-open/filtering getter reuse #3/#4. Physical order is two booleans.
    pub fn read_from(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            first: read_bool(r)?,
            second: read_bool(r)?,
        })
    }
    fn put(self, w: &mut PacketWriter<'_>) {
        w.write_bool(self.first);
        w.write_bool(self.second)
    }
    pub fn write(self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            self.put(w);
            Ok(())
        })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecipeBookSettingsWire {
    pub slots: [RecipeBookTypeSettingsWire; 4],
}
// Pinned <clinit> @0/8/16/24 TypeSettings and bootstrap getters
// lambda$static$5..8 correspond to crafting/furnace/blastFurnace/smoker.
impl RecipeBookSettingsWire {
    pub fn read_from(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            slots: [
                RecipeBookTypeSettingsWire::read_from(r)?,
                RecipeBookTypeSettingsWire::read_from(r)?,
                RecipeBookTypeSettingsWire::read_from(r)?,
                RecipeBookTypeSettingsWire::read_from(r)?,
            ],
        })
    }
    pub fn write(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            for s in self.slots {
                s.put(w)
            }
            Ok(())
        })
    }
}
// Validate X.509 SubjectPublicKeyInfo outer ASN.1 DER SEQUENCE framing and
// definite canonical length within Mojang's 512-byte PublicKey limit.
fn validate_spki_der(der: &[u8]) -> ProtocolResult<()> {
    cap(der.len(), MAX_PUBLIC_KEY_DER)?;
    if der.len() < 2 || der[0] != 0x30 {
        return Err(bad(
            "profile public key DER sequence",
            der.first().copied().map(i32::from).unwrap_or(-1),
        ));
    }
    let b1 = der[1];
    let (header_len, body_len) = if b1 < 0x80 {
        (2usize, usize::from(b1))
    } else if b1 == 0x81 {
        if der.len() < 3 {
            return Err(bad("profile public key DER length", -1));
        }
        let len = usize::from(der[2]);
        if len < 0x80 {
            return Err(bad("noncanonical DER length", len as i32));
        }
        (3usize, len)
    } else if b1 == 0x82 {
        if der.len() < 4 {
            return Err(bad("profile public key DER length", -1));
        }
        let len = usize::from(u16::from_be_bytes([der[2], der[3]]));
        if len < 0x100 {
            return Err(bad("noncanonical DER length", len as i32));
        }
        (4usize, len)
    } else {
        return Err(bad("profile public key DER length tag", i32::from(b1)));
    };
    if header_len.checked_add(body_len) != Some(der.len()) {
        return Err(bad(
            "profile public key DER length mismatch",
            der.len() as i32,
        ));
    }
    Ok(())
}
// TagNetworkSerialization.NetworkPayload.<clinit> @13 VAR_INT,
// @21 collection, @37 Identifier, @40 ID_LIST, @43 map. ResourceKey
// and registry membership are outer context; values are raw registry IDs,
// not holder offsets. No external authority substitutes for this parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagEntryWire {
    pub identifier: Identifier,
    pub ids: Vec<i32>,
}
impl TagEntryWire {
    pub fn identifier(&self) -> &Identifier {
        &self.identifier
    }
    pub fn ids(&self) -> &[i32] {
        &self.ids
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagNetworkPayloadWire {
    entries: Vec<TagEntryWire>,
}
fn tag_count(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<usize> {
    let n = read_varint(r)?;
    if n < 0 {
        return Err(ProtocolError::NegativeLength(n));
    }
    cap(n as usize, max.min(r.remaining()))
}
impl TagNetworkPayloadWire {
    pub fn new(entries: Vec<TagEntryWire>) -> ProtocolResult<Self> {
        let value = Self { entries };
        value.check()?;
        Ok(value)
    }
    fn check(&self) -> ProtocolResult<()> {
        cap(self.entries.len(), MAX_TAGS)?;
        let (mut total, mut seen) = (0, BTreeSet::new());
        for e in &self.entries {
            identifier_bound(e.identifier())?;
            if !seen.insert(e.identifier().as_str()) {
                return Err(bad("duplicate tag key", -1));
            }
            total = sum(total, e.ids.len())?;
            cap(total, MAX_IDS)?;
            for &id in &e.ids {
                check_nonnegative(id, "negative registry tag ID")?;
            }
        }
        Ok(())
    }
    pub fn read_from(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let before = r.remaining();
        let n = tag_count(r, MAX_TAGS)?;
        let mut entries = Vec::with_capacity(n.min(256));
        let mut total = 0;
        let mut seen = BTreeSet::new();
        for _ in 0..n {
            let key = read_utf(r, DEFAULT_MAX_STRING_CHARS)?;
            let identifier = Identifier::parse(&key)?;
            if !seen.insert(identifier.as_str().to_owned()) {
                return Err(bad("duplicate tag key", -1));
            }
            let len = tag_count(r, MAX_IDS - total)?;
            total = sum(total, len)?;
            let mut ids = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                ids.push(check_nonnegative(
                    read_varint(r)?,
                    "negative registry tag ID",
                )?);
            }
            cap(before - r.remaining(), MAX_BODY)?;
            entries.push(TagEntryWire { identifier, ids });
        }
        Self::new(entries)
    }
    pub fn entries(&self) -> &[TagEntryWire] {
        &self.entries
    }
    pub fn members(&self) -> usize {
        self.entries.iter().map(|e| e.ids.len()).sum()
    }
    pub(crate) fn put(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        self.check()?;
        w.write_varint(self.entries.len() as i32);
        for e in &self.entries {
            write_utf(w, e.identifier.as_str(), DEFAULT_MAX_STRING_CHARS)?;
            w.write_varint(e.ids.len() as i32);
            for &id in &e.ids {
                w.write_varint(id);
            }
            cap(w.inner_mut().len(), MAX_BODY)?;
        }
        Ok(())
    }
    pub fn write(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| self.put(w))
    }
}

// MessageSignature.Packed.read @0-5 VarInt minus 1; selector 0 is
// full fixed 256 bytes (MessageSignature.read @0 sipush 256), otherwise
// cache id selector minus one. MessageSignatureCache.createDefault @4
// allocates 128 slots. No signature authenticity or cache hit is inferred.
#[derive(Clone, PartialEq, Eq)]
pub enum PackedMessageSignature {
    Full(Box<[u8; 256]>),
    Cached(u8),
}
impl PackedMessageSignature {
    pub fn read_from(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match read_varint(r)? {
            0 => {
                let bytes: [u8; 256] = r
                    .read_bytes(256)?
                    .try_into()
                    .map_err(|_| bad("signature length", -1))?;
                Ok(Self::Full(Box::new(bytes)))
            }
            v @ 1..=128 => Ok(Self::Cached((v - 1) as u8)),
            v => Err(bad("signature cache selector", v)),
        }
    }
    pub(crate) fn put(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        match self {
            Self::Full(bytes) => {
                w.write_varint(0);
                w.write_slice(bytes.as_ref());
            }
            Self::Cached(id @ 0..=127) => {
                w.write_varint(i32::from(*id) + 1);
            }
            Self::Cached(id) => return Err(bad("signature cache id", i32::from(*id))),
        }
        Ok(())
    }
    pub fn write(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| self.put(w))
    }
}

// RemoteChatSession.Data: UUIDUtil.STREAM_CODEC (16-byte BE UUID) followed by
// ProfilePublicKey.Data: Instant epoch-millis (BE i64), X.509 DER public key
// byteArray(512), and Mojang key signature byteArray(4096). Native runtime
// separately authenticates recipient/session, expiry/revocation, and RSA chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteChatSessionDataWire {
    pub session_id: Uuid,
    pub expires_at_millis: i64,
    pub public_key_der: Vec<u8>,
    pub key_signature: Vec<u8>,
}
impl RemoteChatSessionDataWire {
    pub fn new(
        session_id: Uuid,
        expires_at_millis: i64,
        public_key_der: Vec<u8>,
        key_signature: Vec<u8>,
    ) -> ProtocolResult<Self> {
        let v = Self {
            session_id,
            expires_at_millis,
            public_key_der,
            key_signature,
        };
        v.validate()?;
        Ok(v)
    }
    fn validate(&self) -> ProtocolResult<()> {
        validate_spki_der(&self.public_key_der)?;
        cap(self.key_signature.len(), MAX_KEY_SIGNATURE)?;
        Ok(())
    }
    pub fn read_from(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let session_id = r.read_uuid()?;
        let expires_at_millis = r.read_i64()?;
        let key_len = read_varint(r)?;
        if key_len < 0 {
            return Err(ProtocolError::NegativeLength(key_len));
        }
        let key_len = cap(key_len as usize, MAX_PUBLIC_KEY_DER)?;
        let public_key_der = r.read_bytes(key_len)?.to_vec();
        validate_spki_der(&public_key_der)?;
        let sig_len = read_varint(r)?;
        if sig_len < 0 {
            return Err(ProtocolError::NegativeLength(sig_len));
        }
        let sig_len = cap(sig_len as usize, MAX_KEY_SIGNATURE)?;
        let key_signature = r.read_bytes(sig_len)?.to_vec();
        Ok(Self {
            session_id,
            expires_at_millis,
            public_key_der,
            key_signature,
        })
    }
    pub fn session_id(&self) -> &Uuid {
        &self.session_id
    }
    pub fn write(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        self.validate()?;
        atomic(b, |w| {
            w.write_uuid(&self.session_id);
            w.write_i64(self.expires_at_millis);
            w.write_varint(self.public_key_der.len() as i32);
            w.write_slice(&self.public_key_der);
            w.write_varint(self.key_signature.len() as i32);
            w.write_slice(&self.key_signature);
            Ok(())
        })
    }
}
// SignedMessageBody.Packed @3 stringUtf8(256), @11 INSTANT maps
// LONG via Instant.ofEpochMilli/toEpochMilli, @19 LONG salt, @27
// LastSeenMessages.Packed list of Packed signatures with maximum 20.
#[derive(Clone, PartialEq, Eq)]
pub struct SignedMessageBodyPackedWire {
    pub content: String,
    pub timestamp_millis: i64,
    pub salt: i64,
    pub last_seen: Vec<PackedMessageSignature>,
}
impl SignedMessageBodyPackedWire {
    pub fn read_from(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let content = read_utf(r, CONTENT_UTF16)?;
        let timestamp_millis = r.read_i64()?;
        let salt = r.read_i64()?;
        let n = read_varint(r)?;
        if n < 0 {
            return Err(ProtocolError::NegativeLength(n));
        }
        let n = cap(n as usize, 20.min(r.remaining()))?;
        let mut last_seen = Vec::with_capacity(n);
        for _ in 0..n {
            last_seen.push(PackedMessageSignature::read_from(r)?);
        }
        Ok(Self {
            content,
            timestamp_millis,
            salt,
            last_seen,
        })
    }
    pub(crate) fn put(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        write_utf(w, &self.content, CONTENT_UTF16)?;
        w.write_i64(self.timestamp_millis);
        w.write_i64(self.salt);
        cap(self.last_seen.len(), 20)?;
        w.write_varint(self.last_seen.len() as i32);
        for s in &self.last_seen {
            s.put(w)?;
        }
        Ok(())
    }
    pub fn write(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| self.put(w))
    }
}

// FilterMask.Type.<clinit> ids 0 PASS_THROUGH, 1 FULLY_FILTERED,
// 2 PARTIALLY_FILTERED. Unit, unit, BIT_SET respectively. Java
// ByteBufCodecs$15 uses BitSet.toByteArray/valueOf (LE byte array;
// canonical last byte nonzero), not the long-array helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterMaskWire {
    PassThrough,
    FullyFiltered,
    PartiallyFiltered(Vec<u8>),
}
impl FilterMaskWire {
    pub fn read_from(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match read_varint(r)? {
            0 => Ok(Self::PassThrough),
            1 => Ok(Self::FullyFiltered),
            2 => {
                let n = read_varint(r)?;
                if n < 0 {
                    return Err(ProtocolError::NegativeLength(n));
                }
                let n = cap(n as usize, MAX_FILTER_WIRE)?;
                let bytes = r.read_bytes(n)?.to_vec();
                if bytes.last() == Some(&0) {
                    return Err(bad("noncanonical filter bitset", -1));
                }
                Ok(Self::PartiallyFiltered(bytes))
            }
            v => Err(bad("FilterMask type", v)),
        }
    }
    pub(crate) fn put(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        match self {
            Self::PassThrough => w.write_varint(0),
            Self::FullyFiltered => w.write_varint(1),
            Self::PartiallyFiltered(bytes) => {
                if bytes.last() == Some(&0) {
                    return Err(bad("noncanonical filter bitset", -1));
                }
                cap(bytes.len(), MAX_FILTER_WIRE)?;
                w.write_varint(2);
                w.write_varint(bytes.len() as i32);
                w.write_slice(bytes);
            }
        }
        Ok(())
    }
    pub fn write(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| self.put(w))
    }
}

// LastSeenMessages.Update bootstrap getters offset, acknowledged, checksum;
// ByteBufCodecs$16 delegates to readFixedBitSet/writeFixedBitSet:
// exactly ceil(20/8)=3 LE bytes, no VarInt prefix. Padding is rejected by
// the strict local decoder since Java's writer rejects bits beyond 20.
pub struct LastSeenMessagesUpdateWire {
    pub offset: i32,
    pub bits: FixedBitSet<20>,
    pub checksum: i8,
}
impl LastSeenMessagesUpdateWire {
    pub fn read_from(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let offset = read_varint(r)?;
        let mut raw = r.read_bytes(3)?;
        if raw[2] & 0xf0 != 0 {
            return Err(bad("fixed bitset padding", i32::from(raw[2])));
        }
        let bits = FixedBitSet::<20>::read(&mut raw)?;
        if !raw.is_empty() {
            return Err(bad("fixed bitset cursor", -1));
        }
        Ok(Self {
            offset,
            bits,
            checksum: r.read_i8()?,
        })
    }
    pub fn write(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut bits = BytesMut::new();
        self.bits.write(&mut bits);
        if bits.len() != 3 || bits[2] & 0xf0 != 0 {
            return Err(bad("fixed 20-bit helper output", -1));
        }
        atomic(b, |w| {
            w.write_varint(self.offset);
            w.write_slice(&bits);
            w.write_i8(self.checksum);
            Ok(())
        })
    }
}

// Stat.<clinit> STAT_TYPE registry dispatch; StatType constructor uses
// its value registry codec. Pinned registry IDs are nine types, values
// in four dense static tables: block=1286, item=1658, entity=161,
// custom_stat=78. These are protocol-777 report IDs, not enum guesses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum StatKind {
    Mined = 0,
    Crafted = 1,
    Used = 2,
    Broken = 3,
    PickedUp = 4,
    Dropped = 5,
    Killed = 6,
    KilledBy = 7,
    Custom = 8,
}
impl StatKind {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(match read_varint(r)? {
            0 => Self::Mined,
            1 => Self::Crafted,
            2 => Self::Used,
            3 => Self::Broken,
            4 => Self::PickedUp,
            5 => Self::Dropped,
            6 => Self::Killed,
            7 => Self::KilledBy,
            8 => Self::Custom,
            v => return Err(bad("StatType", v)),
        })
    }
    fn max_value(self) -> i32 {
        match self {
            Self::Mined => 1286,
            Self::Crafted | Self::Used | Self::Broken | Self::PickedUp | Self::Dropped => 1658,
            Self::Killed | Self::KilledBy => 161,
            Self::Custom => 78,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatWire {
    pub kind: StatKind,
    pub value_id: i32,
}
impl StatWire {
    fn validate(self) -> ProtocolResult<()> {
        if !(0..self.kind.max_value()).contains(&self.value_id) {
            return Err(bad("stat registry value", self.value_id));
        }
        Ok(())
    }
    pub fn read_from(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let v = Self {
            kind: StatKind::read(r)?,
            value_id: read_varint(r)?,
        };
        v.validate()?;
        Ok(v)
    }
    pub fn write(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        self.validate()?;
        atomic(b, |w| {
            w.write_varint(self.kind as i32);
            w.write_varint(self.value_id);
            Ok(())
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteDebugSampleTypeWire {
    TickTime,
}
impl RemoteDebugSampleTypeWire {
    pub fn read_from(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match read_varint(r)? {
            0 => Ok(Self::TickTime),
            v => Err(bad("RemoteDebugSampleType", v)),
        }
    }
    pub fn write(self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            w.write_varint(match self {
                Self::TickTime => 0,
            });
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn exact_end(r: &PacketReader<'_>) -> ProtocolResult<()> {
        if r.is_empty() {
            Ok(())
        } else {
            Err(bad(
                "nested standalone trailing bytes",
                r.remaining().min(i32::MAX as usize) as i32,
            ))
        }
    }
    fn sample_spki_der(body_len: usize) -> Vec<u8> {
        let mut der = vec![0x30];
        if body_len < 0x80 {
            der.push(body_len as u8);
        } else if body_len <= 0xff {
            der.push(0x81);
            der.push(body_len as u8);
        } else {
            der.push(0x82);
            der.extend_from_slice(&(body_len as u16).to_be_bytes());
        }
        der.extend(std::iter::repeat_n(0x05u8, body_len));
        der
    }
    fn entry(key: &str, ids: Vec<i32>) -> TagEntryWire {
        TagEntryWire {
            identifier: Identifier::parse(key).unwrap(),
            ids,
        }
    }
    fn tags() -> TagNetworkPayloadWire {
        TagNetworkPayloadWire::new(vec![entry("x:t", vec![0, 300, 0])]).unwrap()
    }
    #[test]
    fn recipe_type() {
        let v = RecipeBookTypeSettingsWire {
            first: true,
            second: false,
        };
        let mut b = BytesMut::new();
        v.write(&mut b).unwrap();
        assert_eq!(&b[..], &[1, 0]);
        assert_eq!(
            RecipeBookTypeSettingsWire::read_from(&mut PacketReader::new(&b)).unwrap(),
            v
        );
    }
    #[test]
    fn recipe_book() {
        let raw = [1, 0, 0, 1, 1, 1, 0, 0];
        let mut r = PacketReader::new(&raw);
        let v = RecipeBookSettingsWire::read_from(&mut r).unwrap();
        exact_end(&r).unwrap();
        let mut b = BytesMut::new();
        v.write(&mut b).unwrap();
        assert_eq!(&b[..], &raw);
    }
    #[test]
    fn recipe_bad_bool() {
        assert!(RecipeBookTypeSettingsWire::read_from(&mut PacketReader::new(&[2, 0])).is_err());
    }
    #[test]
    fn tag_map_26_3_roundtrip() {
        let mut a = BytesMut::new();
        tags().write(&mut a).unwrap();
        assert_eq!(&a[..], b"\x01\x03x:t\x03\x00\xac\x02\x00");
        let mut r = PacketReader::new(&a);
        let v = TagNetworkPayloadWire::read_from(&mut r).unwrap();
        assert!(r.is_empty());
        assert_eq!(v.entries()[0].ids(), &[0, 300, 0]);
        let mut b = BytesMut::new();
        v.write(&mut b).unwrap();
        assert_eq!(a, b);
        for cut in 0..a.len() {
            assert!(TagNetworkPayloadWire::read_from(&mut PacketReader::new(&a[..cut])).is_err());
        }
    }
    #[test]
    fn empty_tag_map() {
        let mut b = BytesMut::new();
        TagNetworkPayloadWire::new(vec![])
            .unwrap()
            .write(&mut b)
            .unwrap();
        let v = TagNetworkPayloadWire::read_from(&mut PacketReader::new(&b)).unwrap();
        assert!(v.entries().is_empty());
        let mut z = BytesMut::new();
        v.write(&mut z).unwrap();
        assert_eq!(b, z);
    }
    #[test]
    fn tag_duplicate_and_bad_id() {
        assert!(
            TagNetworkPayloadWire::new(vec![entry("x:t", vec![1]), entry("x:t", vec![2])]).is_err()
        );
        assert!(TagNetworkPayloadWire::new(vec![entry("x:t", vec![-1])]).is_err());
        assert!(
            TagNetworkPayloadWire::read_from(&mut PacketReader::new(b"\x02\x03x:t\x00\x03x:t\x00"))
                .is_err()
        );
    }
    #[test]
    fn remote_session_roundtrip_and_bounds() {
        for body_len in [4usize, 140, 290] {
            let der = sample_spki_der(body_len);
            let session = RemoteChatSessionDataWire::new(
                Uuid::from_u128(0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10),
                1_700_000_000_123,
                der,
                vec![0xaa; 64],
            )
            .unwrap();
            let mut a = BytesMut::new();
            session.write(&mut a).unwrap();
            let mut r = PacketReader::new(&a);
            let decoded = RemoteChatSessionDataWire::read_from(&mut r).unwrap();
            assert!(r.is_empty());
            assert_eq!(decoded, session);
            assert_eq!(decoded.session_id(), &session.session_id);
            let mut with_tail = a.clone();
            with_tail.extend_from_slice(&[0x55]);
            let mut r2 = PacketReader::new(&with_tail);
            assert_eq!(
                RemoteChatSessionDataWire::read_from(&mut r2).unwrap(),
                session
            );
            assert_eq!(r2.read_u8().unwrap(), 0x55);
            for cut in 0..a.len() {
                assert!(
                    RemoteChatSessionDataWire::read_from(&mut PacketReader::new(&a[..cut]))
                        .is_err()
                );
            }
        }
        // Boundary caps: 512-byte DER key and 4096-byte signature accepted; +1 rejected.
        let max_der = sample_spki_der(508);
        assert_eq!(max_der.len(), 512);
        let max_ok =
            RemoteChatSessionDataWire::new(Uuid::from_u128(9), 42, max_der, vec![0x77; 4096])
                .unwrap();
        let mut wire = BytesMut::new();
        max_ok.write(&mut wire).unwrap();
        assert_eq!(
            RemoteChatSessionDataWire::read_from(&mut PacketReader::new(&wire)).unwrap(),
            max_ok
        );
        // Reject >512 key, >4096 sig, empty DER, non-0x30 DER, noncanonical DER, length mismatch.
        assert!(
            RemoteChatSessionDataWire::new(Uuid::from_u128(1), 0, sample_spki_der(509), vec![])
                .is_err()
        );
        assert!(
            RemoteChatSessionDataWire::new(
                Uuid::from_u128(1),
                0,
                sample_spki_der(4),
                vec![0; 4097]
            )
            .is_err()
        );
        assert!(RemoteChatSessionDataWire::new(Uuid::from_u128(1), 0, vec![], vec![]).is_err());
        assert!(
            RemoteChatSessionDataWire::new(Uuid::from_u128(1), 0, vec![0x31, 0x01, 0x00], vec![])
                .is_err()
        );
        assert!(
            RemoteChatSessionDataWire::new(
                Uuid::from_u128(1),
                0,
                vec![0x30, 0x81, 0x01, 0x00],
                vec![]
            )
            .is_err()
        );
        assert!(
            RemoteChatSessionDataWire::new(
                Uuid::from_u128(1),
                0,
                vec![0x30, 0x05, 0x00, 0x00],
                vec![]
            )
            .is_err()
        );
        // Atomic write failure does not mutate destination buffer.
        let bad = RemoteChatSessionDataWire {
            session_id: Uuid::from_u128(1),
            expires_at_millis: 0,
            public_key_der: vec![0x01, 0x00],
            key_signature: vec![],
        };
        let mut out = BytesMut::from(&b"prefix"[..]);
        assert!(bad.write(&mut out).is_err());
        assert_eq!(&out[..], b"prefix");
    }
    #[test]
    fn signed_body_millis_and_packed() {
        let p = SignedMessageBodyPackedWire {
            content: "x".into(),
            timestamp_millis: 123,
            salt: -2,
            last_seen: vec![PackedMessageSignature::Cached(7)],
        };
        let mut a = BytesMut::new();
        p.write(&mut a).unwrap();
        assert_eq!(
            &a[..],
            b"\x01x\x00\x00\x00\x00\x00\x00\x00\x7b\xff\xff\xff\xff\xff\xff\xff\xfe\x01\x08"
        );
        let mut r = PacketReader::new(&a);
        let v = SignedMessageBodyPackedWire::read_from(&mut r).unwrap();
        assert!(r.is_empty());
        assert!(v == p);
        for cut in 0..a.len() {
            assert!(
                SignedMessageBodyPackedWire::read_from(&mut PacketReader::new(&a[..cut])).is_err()
            );
        }
    }
    #[test]
    fn signed_body_utf16_cap() {
        let p = SignedMessageBodyPackedWire {
            content: "\u{1f642}".repeat(129),
            timestamp_millis: 0,
            salt: 0,
            last_seen: vec![],
        };
        assert!(p.write(&mut BytesMut::new()).is_err());
    }
    #[test]
    fn filter_branches() {
        for (p, bytes) in [
            (FilterMaskWire::PassThrough, vec![0]),
            (FilterMaskWire::FullyFiltered, vec![1]),
            (
                FilterMaskWire::PartiallyFiltered(vec![1, 2]),
                vec![2, 2, 1, 2],
            ),
        ] {
            let mut a = BytesMut::new();
            p.write(&mut a).unwrap();
            assert_eq!(&a[..], &bytes);
            let mut r = PacketReader::new(&a);
            assert_eq!(FilterMaskWire::read_from(&mut r).unwrap(), p);
            assert!(r.is_empty());
            for cut in 0..a.len() {
                assert!(FilterMaskWire::read_from(&mut PacketReader::new(&a[..cut])).is_err());
            }
        }
        assert!(FilterMaskWire::read_from(&mut PacketReader::new(&[3])).is_err());
        assert!(FilterMaskWire::read_from(&mut PacketReader::new(&[2, 1, 0])).is_err());
    }
    #[test]
    fn last_seen_update_fixed20() {
        let mut bits = FixedBitSet::<20>::new();
        bits.set(0, true);
        bits.set(19, true);
        let mut a = BytesMut::new();
        LastSeenMessagesUpdateWire {
            offset: 300,
            bits,
            checksum: -2,
        }
        .write(&mut a)
        .unwrap();
        assert_eq!(&a[..], &[0xac, 2, 1, 0, 8, 0xfe]);
        let mut r = PacketReader::new(&a);
        let v = LastSeenMessagesUpdateWire::read_from(&mut r).unwrap();
        assert!(v.bits.get(19));
        let mut b = BytesMut::new();
        v.write(&mut b).unwrap();
        assert_eq!(a, b);
    }
    #[test]
    fn fixed_padding_reject() {
        assert!(
            LastSeenMessagesUpdateWire::read_from(&mut PacketReader::new(&[0, 0, 0, 0x80, 0]))
                .is_err()
        );
    }
    #[test]
    fn stat_dispatch() {
        for kind in [
            StatKind::Mined,
            StatKind::Crafted,
            StatKind::Used,
            StatKind::Broken,
            StatKind::PickedUp,
            StatKind::Dropped,
            StatKind::Killed,
            StatKind::KilledBy,
            StatKind::Custom,
        ] {
            let p = StatWire {
                kind,
                value_id: kind.max_value() - 1,
            };
            let mut a = BytesMut::new();
            p.write(&mut a).unwrap();
            let mut r = PacketReader::new(&a);
            assert_eq!(StatWire::read_from(&mut r).unwrap(), p);
            assert!(r.is_empty());
            assert!(
                StatWire {
                    kind,
                    value_id: kind.max_value()
                }
                .write(&mut BytesMut::new())
                .is_err()
            );
        }
        assert!(StatWire::read_from(&mut PacketReader::new(&[9, 0])).is_err());
    }
    #[test]
    fn debug_sample_type() {
        let mut b = BytesMut::new();
        RemoteDebugSampleTypeWire::TickTime.write(&mut b).unwrap();
        assert_eq!(&b[..], &[0]);
        assert_eq!(
            RemoteDebugSampleTypeWire::read_from(&mut PacketReader::new(&b)).unwrap(),
            RemoteDebugSampleTypeWire::TickTime
        );
        assert!(RemoteDebugSampleTypeWire::read_from(&mut PacketReader::new(&[1])).is_err());
    }
    #[test]
    fn recipe_type_second_roundtrip() {
        let raw = [0, 1];
        let v = RecipeBookTypeSettingsWire::read_from(&mut PacketReader::new(&raw)).unwrap();
        let mut b = BytesMut::new();
        v.write(&mut b).unwrap();
        assert_eq!(&b[..], &raw);
    }
    #[test]
    fn recipe_all_closed_roundtrip() {
        let raw = [0; 8];
        let v = RecipeBookSettingsWire::read_from(&mut PacketReader::new(&raw)).unwrap();
        let mut b = BytesMut::new();
        v.write(&mut b).unwrap();
        assert_eq!(&b[..], &raw);
    }
    #[test]
    fn tag_map_two_roundtrip() {
        let p =
            TagNetworkPayloadWire::new(vec![entry("x:b", vec![]), entry("x:a", vec![7])]).unwrap();
        let mut a = BytesMut::new();
        p.write(&mut a).unwrap();
        let v = TagNetworkPayloadWire::read_from(&mut PacketReader::new(&a)).unwrap();
        let mut b = BytesMut::new();
        v.write(&mut b).unwrap();
        assert_eq!(a, b);
    }
    #[test]
    fn empty_signed_roundtrip() {
        let p = SignedMessageBodyPackedWire {
            content: String::new(),
            timestamp_millis: 0,
            salt: i64::MAX,
            last_seen: vec![],
        };
        let mut a = BytesMut::new();
        p.write(&mut a).unwrap();
        assert!(SignedMessageBodyPackedWire::read_from(&mut PacketReader::new(&a)).unwrap() == p);
    }
    #[test]
    fn last_seen_zero_roundtrip() {
        let v = LastSeenMessagesUpdateWire {
            offset: 0,
            bits: FixedBitSet::<20>::new(),
            checksum: 0,
        };
        let mut a = BytesMut::new();
        v.write(&mut a).unwrap();
        let v = LastSeenMessagesUpdateWire::read_from(&mut PacketReader::new(&a)).unwrap();
        let mut b = BytesMut::new();
        v.write(&mut b).unwrap();
        assert_eq!(a, b);
    }
    #[test]
    fn negative_and_overflow_varint() {
        assert!(
            TagNetworkPayloadWire::read_from(&mut PacketReader::new(&[
                0xff, 0xff, 0xff, 0xff, 0x0f
            ]))
            .is_err()
        );
        assert!(
            TagNetworkPayloadWire::read_from(&mut PacketReader::new(&[
                0xff, 0xff, 0xff, 0xff, 0x10
            ]))
            .is_err()
        );
    }
}
