#![forbid(unsafe_code)]
//! MC 26.3 Login body codecs; no authentication or authorization.
//! Official inner server-26.3.jar SHA256
//! a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6.
//! Query answer writer uses nullable marker + channel-specific terminal bytes.
//! Vanilla readUnknownPayload discards the entire tail (including marker);
//! our typed ingress explicitly validates canonical writer framing instead.
//! Unknown query channels remain opaque and must not authorize login.
use crate::generated::packet_ids::login;
use crate::packets::{ClientboundPacket, ServerboundPacket};
use crate::state::ProtocolState;
use crate::types::{
    DEFAULT_MAX_STRING_CHARS, Identifier, PacketReader, PacketWriter, ProtocolError,
    ProtocolResult, varint_len,
};
use bytes::BytesMut;
use std::fmt;

/// Official readUnknownPayload bound in both supplied query javap excerpts.
pub const MAX_QUERY_TAIL: usize = 1_048_576;
/// Official ClientboundStoreCookiePacket.<clinit> @16/19 byteArray(5120).
pub const LOCAL_MAX_COOKIE_PAYLOAD: usize = 5120;
pub const LOCAL_MAX_COOKIE_WIRE_TAIL: usize = 64 * 1024;

fn check_len(len: usize, max: usize) -> ProtocolResult<()> {
    if len > max {
        Err(ProtocolError::LengthExceedsLimit { len, max })
    } else {
        Ok(())
    }
}
fn read_tail(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<Vec<u8>> {
    let n = r.remaining();
    check_len(n, max)?;
    Ok(r.read_bytes(n)?.to_vec())
}
fn end(r: &PacketReader<'_>, packet_id: i32) -> ProtocolResult<()> {
    if r.is_empty() {
        Ok(())
    } else {
        Err(ProtocolError::TrailingBytes {
            packet_id,
            remaining: r.remaining(),
        })
    }
}
fn bad(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn varint(r: &mut PacketReader<'_>) -> ProtocolResult<i32> {
    let mut n = 0u32;
    for i in 0..5usize {
        let b = r.read_u8()?;
        if i == 4 && b & 0xf0 != 0 {
            return Err(bad("login VarInt overflow", i32::from(b)));
        }
        n |= u32::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            let v = n as i32;
            if varint_len(v) != i + 1 {
                return Err(bad("login noncanonical VarInt", v));
            }
            return Ok(v);
        }
    }
    Err(bad("login VarInt too long", 5))
}
fn count(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<usize> {
    let n = varint(r)?;
    if n < 0 {
        return Err(ProtocolError::NegativeLength(n));
    }
    check_len(n as usize, max)?;
    Ok(n as usize)
}
fn id(r: &mut PacketReader<'_>) -> ProtocolResult<Identifier> {
    let n = count(r, DEFAULT_MAX_STRING_CHARS * 3)?;
    let bytes = r.read_bytes(n)?;
    let name = std::str::from_utf8(bytes).map_err(|_| bad("login identifier UTF8", -1))?;
    check_len(name.encode_utf16().count(), DEFAULT_MAX_STRING_CHARS)?;
    Identifier::parse(name)
}
fn boolean(r: &mut PacketReader<'_>) -> ProtocolResult<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        v => Err(bad("login nullable boolean", i32::from(v))),
    }
}
fn bounded_optional(v: Option<&[u8]>, max: usize) -> ProtocolResult<()> {
    if let Some(v) = v {
        check_len(v.len(), max)?;
    }
    Ok(())
}

#[derive(Clone, PartialEq, Eq)]
pub struct CustomQuery {
    pub transaction_id: i32,
    pub channel: Identifier,
    // Outgoing extension-supplied bytes have no length prefix here.
    // Vanilla registers no query reader: the actual decoded branch discards
    // the unknown tail and its canonical writer emits no discarded bytes.
    payload: Vec<u8>,
    discarded_tail_len: Option<usize>,
}
impl fmt::Debug for CustomQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomQuery")
            .field("transaction_id", &self.transaction_id)
            .field("payload_len", &self.payload.len())
            .field("discarded_tail_len", &self.discarded_tail_len)
            .finish_non_exhaustive()
    }
}
impl CustomQuery {
    pub fn new(transaction_id: i32, channel: Identifier, payload: Vec<u8>) -> ProtocolResult<Self> {
        check_len(payload.len(), MAX_QUERY_TAIL)?;
        Ok(Self {
            transaction_id,
            channel,
            payload,
            discarded_tail_len: None,
        })
    }
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
    pub fn discarded_tail_len(&self) -> Option<usize> {
        self.discarded_tail_len
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        // The exact Java readUnknownPayload @25 skipBytes then returns
        // DiscardedQueryPayload; that type's write @0 returns without bytes.
        let transaction_id = varint(r)?;
        let channel = id(r)?;
        let n = r.remaining();
        check_len(n, MAX_QUERY_TAIL)?;
        r.read_bytes(n)?;
        Ok(Self {
            transaction_id,
            channel,
            payload: Vec::new(),
            discarded_tail_len: Some(n),
        })
    }
}
impl ClientboundPacket for CustomQuery {
    const STATE: ProtocolState = ProtocolState::Login;
    const PACKET_ID: i32 = login::clientbound::CUSTOM_QUERY;
    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        check_len(self.payload.len(), MAX_QUERY_TAIL)?;
        let mut temp = BytesMut::new();
        let mut w = PacketWriter::new(&mut temp);
        w.write_varint(self.transaction_id);
        w.write_identifier(&self.channel)?;
        w.write_slice(&self.payload);
        buf.extend_from_slice(&temp);
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct CookieRequest {
    pub key: Identifier,
}
impl fmt::Debug for CookieRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CookieRequest").finish_non_exhaustive()
    }
}
impl CookieRequest {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let key = id(r)?;
        end(r, <Self as ClientboundPacket>::PACKET_ID)?;
        Ok(Self { key })
    }
}
impl ClientboundPacket for CookieRequest {
    const STATE: ProtocolState = ProtocolState::Login;
    const PACKET_ID: i32 = login::clientbound::COOKIE_REQUEST;
    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        // Javap ctor/write respectively read/writeIdentifier only.
        let mut temp = BytesMut::new();
        PacketWriter::new(&mut temp).write_identifier(&self.key)?;
        buf.extend_from_slice(&temp);
        Ok(())
    }
}

/// Source-compatibility contract. The concrete implementation follows the
/// verified 26.3 framing. Public compatibility methods below never use an
/// arbitrary adapter to bless a body accepted by the actual decoder.
pub trait VerifiedQueryAnswerCodec {
    fn decode_nullable_raw(
        &self,
        r: &mut PacketReader<'_>,
        max_payload: usize,
    ) -> ProtocolResult<Option<Vec<u8>>>;
    fn encode_nullable_raw(
        &self,
        w: &mut PacketWriter<'_>,
        value: Option<&[u8]>,
        max_tail: usize,
    ) -> ProtocolResult<()>;
}
pub trait VerifiedCookiePayloadCodec {
    fn decode_nullable_cookie(
        &self,
        r: &mut PacketReader<'_>,
        max_payload: usize,
    ) -> ProtocolResult<Option<Vec<u8>>>;
    fn encode_nullable_cookie(
        &self,
        w: &mut PacketWriter<'_>,
        value: Option<&[u8]>,
        max_payload: usize,
        max_wire: usize,
    ) -> ProtocolResult<()>;
}
pub struct Login263Codec;
impl VerifiedQueryAnswerCodec for Login263Codec {
    fn decode_nullable_raw(
        &self,
        r: &mut PacketReader<'_>,
        max_payload: usize,
    ) -> ProtocolResult<Option<Vec<u8>>> {
        // ServerboundCustomQueryAnswerPacket.write @19 -> writeNullable:
        // false is exact terminal None; true is terminal channel payload.
        check_len(r.remaining(), max_payload.min(MAX_QUERY_TAIL))?;
        let value = if boolean(r)? {
            Some(read_tail(
                r,
                max_payload.saturating_sub(1).min(MAX_QUERY_TAIL - 1),
            )?)
        } else {
            None
        };
        end(r, login::serverbound::CUSTOM_QUERY_ANSWER)?;
        Ok(value)
    }
    fn encode_nullable_raw(
        &self,
        w: &mut PacketWriter<'_>,
        value: Option<&[u8]>,
        max_tail: usize,
    ) -> ProtocolResult<()> {
        let max = max_tail.min(MAX_QUERY_TAIL);
        check_len(
            value.map_or(0, <[u8]>::len).checked_add(1).ok_or(
                ProtocolError::LengthExceedsLimit {
                    len: usize::MAX,
                    max,
                },
            )?,
            max,
        )?;
        w.write_bool(value.is_some());
        if let Some(value) = value {
            w.write_slice(value);
        }
        Ok(())
    }
}
impl VerifiedCookiePayloadCodec for Login263Codec {
    fn decode_nullable_cookie(
        &self,
        r: &mut PacketReader<'_>,
        max_payload: usize,
    ) -> ProtocolResult<Option<Vec<u8>>> {
        // ServerboundCookieResponsePacket ctor @9 readNullable on
        // ClientboundStoreCookie PAYLOAD_STREAM_CODEC: bool + byteArray(5120).
        if !boolean(r)? {
            return Ok(None);
        }
        let n = count(r, max_payload.min(LOCAL_MAX_COOKIE_PAYLOAD))?;
        Ok(Some(r.read_bytes(n)?.to_vec()))
    }
    fn encode_nullable_cookie(
        &self,
        w: &mut PacketWriter<'_>,
        value: Option<&[u8]>,
        max_payload: usize,
        max_wire: usize,
    ) -> ProtocolResult<()> {
        bounded_optional(value, max_payload.min(LOCAL_MAX_COOKIE_PAYLOAD))?;
        let n = value.map_or(1, |v| 1 + varint_len(v.len() as i32) + v.len());
        check_len(n, max_wire)?;
        w.write_bool(value.is_some());
        if let Some(v) = value {
            w.write_prefixed_bytes(v)?;
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct CustomQueryAnswer {
    pub transaction_id: i32,
    payload: Option<Vec<u8>>,
    wire_tail: Vec<u8>,
}
impl fmt::Debug for CustomQueryAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomQueryAnswer")
            .field("transaction_id", &self.transaction_id)
            .field("present", &self.payload.is_some())
            .field("payload_len", &self.payload.as_ref().map(Vec::len))
            .finish_non_exhaustive()
    }
}
impl CustomQueryAnswer {
    pub fn new(transaction_id: i32, payload: Option<Vec<u8>>) -> ProtocolResult<Self> {
        let mut raw = BytesMut::new();
        Login263Codec.encode_nullable_raw(
            &mut PacketWriter::new(&mut raw),
            payload.as_deref(),
            MAX_QUERY_TAIL,
        )?;
        Ok(Self {
            transaction_id,
            payload,
            wire_tail: raw.to_vec(),
        })
    }
    /// Parse canonical writer-form tail rather than promoting an arbitrary
    /// discard capture into an authorized/typed query answer.
    pub fn from_captured_tail(transaction_id: i32, wire_tail: Vec<u8>) -> ProtocolResult<Self> {
        let payload = Login263Codec
            .decode_nullable_raw(&mut PacketReader::new(&wire_tail), MAX_QUERY_TAIL)?;
        Self::new(transaction_id, payload)
    }
    pub fn captured_tail(&self) -> &[u8] {
        &self.wire_tail
    }
    pub fn payload(&self) -> Option<&[u8]> {
        self.payload.as_deref()
    }
    pub fn decode_nullable_with<C: VerifiedQueryAnswerCodec>(
        &self,
        _c: &C,
    ) -> ProtocolResult<Option<Vec<u8>>> {
        Ok(self.payload.clone())
    }
    pub fn from_nullable_with<C: VerifiedQueryAnswerCodec>(
        transaction_id: i32,
        value: Option<&[u8]>,
        _c: &C,
    ) -> ProtocolResult<Self> {
        bounded_optional(value, MAX_QUERY_TAIL - 1)?;
        Self::new(transaction_id, value.map(<[u8]>::to_vec))
    }
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut temp = BytesMut::new();
        let mut w = PacketWriter::new(&mut temp);
        w.write_varint(self.transaction_id);
        Login263Codec.encode_nullable_raw(&mut w, self.payload(), MAX_QUERY_TAIL)?;
        buf.extend_from_slice(&temp);
        Ok(())
    }
}
impl ServerboundPacket for CustomQueryAnswer {
    const STATE: ProtocolState = ProtocolState::Login;
    const PACKET_ID: i32 = login::serverbound::CUSTOM_QUERY_ANSWER;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let tx = varint(r)?;
        let payload = Login263Codec.decode_nullable_raw(r, MAX_QUERY_TAIL)?;
        Self::new(tx, payload)
    }
}

/// Audit-only raw envelope; only decode_with promotes a validated payload.
#[derive(Clone, PartialEq, Eq)]
pub struct CookieResponseCapture {
    pub key: Identifier,
    wire_tail: Vec<u8>,
}
impl fmt::Debug for CookieResponseCapture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CookieResponseCapture")
            .field("opaque_tail_len", &self.wire_tail.len())
            .finish_non_exhaustive()
    }
}
impl CookieResponseCapture {
    pub fn capture(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let key = id(r)?;
        let wire_tail = read_tail(r, LOCAL_MAX_COOKIE_WIRE_TAIL)?;
        Ok(Self { key, wire_tail })
    }
    pub fn encode_capture(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        check_len(self.wire_tail.len(), LOCAL_MAX_COOKIE_WIRE_TAIL)?;
        let mut temp = BytesMut::new();
        let mut w = PacketWriter::new(&mut temp);
        w.write_identifier(&self.key)?;
        w.write_slice(&self.wire_tail);
        buf.extend_from_slice(&temp);
        Ok(())
    }
    pub fn decode_with<C: VerifiedCookiePayloadCodec>(
        self,
        _c: &C,
    ) -> ProtocolResult<CookieResponse> {
        let mut r = PacketReader::new(&self.wire_tail);
        let payload = Login263Codec.decode_nullable_cookie(&mut r, LOCAL_MAX_COOKIE_PAYLOAD)?;
        end(&r, login::serverbound::COOKIE_RESPONSE)?;
        CookieResponse::new(self.key, payload)
    }
}
#[derive(Clone, PartialEq, Eq)]
pub struct CookieResponse {
    pub key: Identifier,
    payload: Option<Vec<u8>>,
}
impl fmt::Debug for CookieResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CookieResponse")
            .field("present", &self.payload.is_some())
            .field("payload_len", &self.payload.as_ref().map(Vec::len))
            .finish_non_exhaustive()
    }
}
impl CookieResponse {
    pub fn new(key: Identifier, payload: Option<Vec<u8>>) -> ProtocolResult<Self> {
        bounded_optional(payload.as_deref(), LOCAL_MAX_COOKIE_PAYLOAD)?;
        Ok(Self { key, payload })
    }
    pub fn payload(&self) -> Option<&[u8]> {
        self.payload.as_deref()
    }
    pub fn decode_with<C: VerifiedCookiePayloadCodec>(
        r: &mut PacketReader<'_>,
        _c: &C,
    ) -> ProtocolResult<Self> {
        Self::decode(r)
    }
    pub fn encode_body_with<C: VerifiedCookiePayloadCodec>(
        &self,
        buf: &mut BytesMut,
        _c: &C,
    ) -> ProtocolResult<()> {
        self.encode_body(buf)
    }
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut temp = BytesMut::new();
        let mut w = PacketWriter::new(&mut temp);
        w.write_identifier(&self.key)?;
        Login263Codec.encode_nullable_cookie(
            &mut w,
            self.payload(),
            LOCAL_MAX_COOKIE_PAYLOAD,
            LOCAL_MAX_COOKIE_WIRE_TAIL,
        )?;
        buf.extend_from_slice(&temp);
        Ok(())
    }
}
impl ServerboundPacket for CookieResponse {
    const STATE: ProtocolState = ProtocolState::Login;
    const PACKET_ID: i32 = login::serverbound::COOKIE_RESPONSE;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let key = id(r)?;
        let payload = Login263Codec.decode_nullable_cookie(r, LOCAL_MAX_COOKIE_PAYLOAD)?;
        end(r, Self::PACKET_ID)?;
        Self::new(key, payload)
    }
}
// Direction/state dispatch is per phase; no cross-phase ID fallback. A
// CustomQueryAnswer capture is useful for an unknown-payload discard path,
// not for marking a pending login query accepted. Cookie data never implies
// authentication, permission, connection resumption, or identity. Caller
// validates actual connection/login phase, matching outstanding transaction/
// key/channel, consume-once semantics, expiry, authorized payload codec and
// security policy before using data. Do not log raw payloads or cookie keys.

#[cfg(test)]
mod tests {
    use super::*;
    fn id() -> Identifier {
        Identifier::parse("minecraft:test").unwrap()
    }
    fn rr(b: &[u8]) -> PacketReader<'_> {
        PacketReader::new(b)
    }
    #[test]
    fn packet_ids_and_states() {
        assert_eq!(<CustomQuery as ClientboundPacket>::PACKET_ID, 4);
        assert_eq!(<CookieRequest as ClientboundPacket>::PACKET_ID, 5);
        assert_eq!(<CustomQueryAnswer as ServerboundPacket>::PACKET_ID, 2);
        assert_eq!(<CookieResponse as ServerboundPacket>::PACKET_ID, 4);
        assert!(matches!(
            <CustomQuery as ClientboundPacket>::STATE,
            ProtocolState::Login
        ));
        assert!(matches!(
            <CookieRequest as ClientboundPacket>::STATE,
            ProtocolState::Login
        ));
        assert!(matches!(
            <CustomQueryAnswer as ServerboundPacket>::STATE,
            ProtocolState::Login
        ));
        assert!(matches!(
            <CookieResponse as ServerboundPacket>::STATE,
            ProtocolState::Login
        ));
    }
    #[test]
    fn query_varint_identifier_raw_tail_roundtrip() {
        let q = CustomQuery::new(300, id(), vec![0, 0xff, 7]).unwrap();
        let mut b = BytesMut::new();
        q.encode(&mut b).unwrap();
        let mut expected = vec![0xac, 0x02, 14];
        expected.extend_from_slice(b"minecraft:test");
        expected.extend_from_slice(&[0, 0xff, 7]);
        assert_eq!(&b[..], expected.as_slice());
        let mut r = rr(&b);
        let decoded = CustomQuery::decode_body(&mut r).unwrap();
        assert!(r.is_empty());
        assert_eq!(decoded.transaction_id, q.transaction_id);
        assert_eq!(decoded.channel, q.channel);
        assert_eq!(decoded.discarded_tail_len(), Some(3));
        assert!(decoded.payload().is_empty());
        let mut canonical = BytesMut::new();
        decoded.encode(&mut canonical).unwrap();
        assert_eq!(&canonical[..], &b[..b.len() - 3]);
    }
    #[test]
    fn query_max_and_empty_tail() {
        let q = CustomQuery::new(0, id(), vec![0; MAX_QUERY_TAIL]).unwrap();
        let mut b = BytesMut::new();
        q.encode(&mut b).unwrap();
        let decoded = CustomQuery::decode_body(&mut rr(&b)).unwrap();
        assert_eq!(decoded.discarded_tail_len(), Some(MAX_QUERY_TAIL));
        assert!(decoded.payload().is_empty());
        b.extend_from_slice(&[1]);
        assert!(matches!(
            CustomQuery::decode_body(&mut rr(&b)),
            Err(ProtocolError::LengthExceedsLimit { .. })
        ));
        let q = CustomQuery::new(-1, id(), Vec::new()).unwrap();
        let mut b = BytesMut::new();
        q.encode(&mut b).unwrap();
        let decoded = CustomQuery::decode_body(&mut rr(&b)).unwrap();
        assert_eq!(decoded.transaction_id, q.transaction_id);
        assert_eq!(decoded.channel, q.channel);
        assert_eq!(decoded.discarded_tail_len(), Some(0));
    }
    #[test]
    fn cookie_request_identifier_only_roundtrip() {
        let p = CookieRequest { key: id() };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        let mut e = vec![14];
        e.extend_from_slice(b"minecraft:test");
        assert_eq!(&b[..], e.as_slice());
        assert_eq!(CookieRequest::decode_body(&mut rr(&b)).unwrap(), p);
        b.extend_from_slice(&[0]);
        assert!(matches!(
            CookieRequest::decode_body(&mut rr(&b)),
            Err(ProtocolError::TrailingBytes { .. })
        ));
    }
    #[test]
    fn answer_nullable_writer_roundtrip() {
        for (raw, value) in [
            (vec![0], None),
            (vec![1], Some(vec![])),
            (vec![1, 0xaa, 0xff], Some(vec![0xaa, 0xff])),
        ] {
            let a = CustomQueryAnswer::from_captured_tail(-1, raw.clone()).unwrap();
            let mut b = BytesMut::new();
            a.encode_body(&mut b).unwrap();
            assert_eq!(&b[..5], &[0xff, 0xff, 0xff, 0xff, 0x0f]);
            assert_eq!(&b[5..], raw.as_slice());
            let decoded = CustomQueryAnswer::decode(&mut rr(&b)).unwrap();
            assert_eq!(decoded, a);
            assert_eq!(decoded.payload(), value.as_deref());
        }
        for raw in [vec![], vec![0, 9], vec![2], vec![0xfe, 0xff]] {
            assert!(CustomQueryAnswer::from_captured_tail(-1, raw).is_err());
        }
    }
    #[test]
    fn answer_raw_cap_includes_whole_tail() {
        let a = CustomQueryAnswer::new(2, Some(vec![1; MAX_QUERY_TAIL - 1])).unwrap();
        let mut b = BytesMut::new();
        a.encode_body(&mut b).unwrap();
        assert_eq!(CustomQueryAnswer::decode(&mut rr(&b)).unwrap(), a);
        b.extend_from_slice(&[1]);
        assert!(matches!(
            CustomQueryAnswer::decode(&mut rr(&b)),
            Err(ProtocolError::LengthExceedsLimit { .. })
        ));
    }
    #[test]
    fn malformed_known_prefixes() {
        assert!(CustomQueryAnswer::decode(&mut rr(&[0x80])).is_err());
        assert!(CustomQuery::decode_body(&mut rr(&[0, 0x05, b'a'])).is_err());
        assert!(CookieRequest::decode_body(&mut rr(&[0x01, 0xff])).is_err());
    }

    #[test]
    fn optional_query_concrete_preserves_absent_present_empty() {
        for value in [None, Some(&[][..]), Some(&[6, 8, 0xff][..])] {
            let a = CustomQueryAnswer::from_nullable_with(9, value, &Login263Codec).unwrap();
            let mut b = BytesMut::new();
            a.encode_body(&mut b).unwrap();
            assert_eq!(
                CustomQueryAnswer::decode(&mut rr(&b))
                    .unwrap()
                    .decode_nullable_with(&Login263Codec)
                    .unwrap()
                    .as_deref(),
                value
            );
        }
    }
    #[test]
    fn cookie_response_capture_and_canonical_roundtrip() {
        for (payload, tail) in [
            (None, vec![0]),
            (Some(vec![]), vec![1, 0]),
            (Some(vec![1, 2, 0xff, 0]), vec![1, 4, 1, 2, 0xff, 0]),
        ] {
            let p = CookieResponse::new(id(), payload).unwrap();
            let mut b = BytesMut::new();
            p.encode_body(&mut b).unwrap();
            let expected = [b"\x0eminecraft:test".to_vec(), tail].concat();
            assert_eq!(&b[..], expected.as_slice());
            let c = CookieResponseCapture::capture(&mut rr(&b)).unwrap();
            let mut same = BytesMut::new();
            c.encode_capture(&mut same).unwrap();
            assert_eq!(same, b);
            assert_eq!(c.decode_with(&Login263Codec).unwrap(), p);
            assert_eq!(CookieResponse::decode(&mut rr(&b)).unwrap(), p);
            for i in 0..b.len() {
                assert!(CookieResponse::decode(&mut rr(&b[..i])).is_err());
            }
            b.extend_from_slice(&[0]);
            assert!(CookieResponse::decode(&mut rr(&b)).is_err());
        }
    }
    #[test]
    fn cookie_cap_and_malformed() {
        assert!(CookieResponse::new(id(), Some(vec![0; LOCAL_MAX_COOKIE_PAYLOAD + 1])).is_err());
        let p = CookieResponse::new(id(), Some(vec![0; LOCAL_MAX_COOKIE_PAYLOAD])).unwrap();
        let mut b = BytesMut::new();
        p.encode_body(&mut b).unwrap();
        assert_eq!(CookieResponse::decode(&mut rr(&b)).unwrap(), p);
        for raw in [
            &[0, 1][..],
            &[1][..],
            &[1, 2, 0x41][..],
            &[2][..],
            &[][..],
            &[1, 0x80, 0],
            &[1, 0x81, 0x28],
            &[1, 0xff, 0xff, 0xff, 0xff, 0x0f],
        ] {
            let mut b = BytesMut::from(&b"\x0eminecraft:test"[..]);
            b.extend_from_slice(raw);
            assert!(CookieResponse::decode(&mut rr(&b)).is_err());
        }
    }
    #[test]
    fn s4i_login_cookie_and_custom_query_wire_parity() {
        // Official packet constructors/write methods: Identifier then
        // nullable byteArray(5120) for cookie; VarInt transaction, Identifier,
        // unframed extension payload for query. Java's unknown-answer read
        // discards the whole tail; Arrow's extension route intentionally
        // requires canonical writer-form nullable framing.
        let key = Identifier::parse("arrow:k").unwrap();
        let mut body = BytesMut::new();
        CookieRequest { key: key.clone() }
            .encode(&mut body)
            .unwrap();
        assert_eq!(&body[..], b"\x07arrow:k");
        assert_eq!(
            CookieRequest::decode_body(&mut PacketReader::new(&body))
                .unwrap()
                .key,
            key
        );
        body.clear();
        let resp = CookieResponse::new(key.clone(), Some(vec![0x12, 0x34])).unwrap();
        resp.encode_body(&mut body).unwrap();
        assert_eq!(&body[..], b"\x07arrow:k\x01\x02\x12\x34");
        assert_eq!(
            CookieResponse::decode(&mut PacketReader::new(&body))
                .unwrap()
                .payload(),
            Some(&[0x12, 0x34][..])
        );
        body.clear();
        CookieResponse::new(key.clone(), None)
            .unwrap()
            .encode_body(&mut body)
            .unwrap();
        assert_eq!(&body[..], b"\x07arrow:k\x00");
        body.extend_from_slice(&[0]);
        assert!(CookieResponse::decode(&mut PacketReader::new(&body)).is_err());
        assert!(CookieResponse::new(key.clone(), Some(vec![0; 5121])).is_err());
        body.clear();
        CookieResponse::new(key.clone(), Some(vec![0; 5120]))
            .unwrap()
            .encode_body(&mut body)
            .unwrap();
        assert_eq!(
            CookieResponse::decode(&mut PacketReader::new(&body))
                .unwrap()
                .payload()
                .unwrap()
                .len(),
            5120
        );

        body.clear();
        CustomQuery::new(300, key, vec![0xab, 0xcd])
            .unwrap()
            .encode(&mut body)
            .unwrap();
        assert_eq!(&body[..], b"\xac\x02\x07arrow:k\xab\xcd");
        let decoded = CustomQuery::decode_body(&mut PacketReader::new(&body)).unwrap();
        assert_eq!(decoded.discarded_tail_len(), Some(2));
        assert!(
            decoded.payload().is_empty(),
            "discarded Java query is not a typed extension receipt"
        );
        body.clear();
        CustomQueryAnswer::new(300, Some(vec![0xab, 0xcd]))
            .unwrap()
            .encode_body(&mut body)
            .unwrap();
        assert_eq!(&body[..], b"\xac\x02\x01\xab\xcd");
        assert_eq!(
            CustomQueryAnswer::decode(&mut PacketReader::new(&body))
                .unwrap()
                .payload(),
            Some(&[0xab, 0xcd][..])
        );
        assert!(CustomQueryAnswer::decode(&mut PacketReader::new(b"\xac\x02\x00\x01")).is_err());
        assert!(CustomQueryAnswer::decode(&mut PacketReader::new(b"\xac\x02\x02")).is_err());
    }
}
