#![forbid(unsafe_code)]
//! Play S2C protocol 777 body codecs, not transport, cookie persistence,
//! credential access, URL fetch or native send. Cookie cap and server-link
//! discriminants are verified against pinned Java; MOTD and custom link
//! labels use the shared semantic text Component/basic Style branch.
//! Other registry-dependent content remains explicitly unsupported.
use crate::packets::play_s2c_items_trade_map::MapNameWire;
use crate::{
    generated::packet_ids::play,
    packets::ClientboundPacket,
    state::ProtocolState,
    types::{
        DEFAULT_MAX_ARRAY_LEN, DEFAULT_MAX_STRING_CHARS, Identifier, PacketReader, PacketWriter,
        ProtocolError, ProtocolResult,
    },
};
use bytes::BytesMut;
use std::collections::BTreeSet;
type R<T> = ProtocolResult<T>;
// Local admission bounds, not Java default constants unless marked below.
const MAX_BODY: usize = 2 * DEFAULT_MAX_ARRAY_LEN;
const MAX_UTF: usize = DEFAULT_MAX_STRING_CHARS;
const MAX_CUSTOM_PAYLOAD: usize = DEFAULT_MAX_ARRAY_LEN;
const MAX_COOKIE_VALUE: usize = 5120;
const MAX_POST_EFFECTS: usize = 64; // prior project cap, Java list() default not shown
const MAX_ICON_VALUE: usize = 65_536;
// Verified CustomReportDetails.<clinit> offsets 5,11,17.
const MAX_REPORT_KEY: usize = 128;
const MAX_REPORT_VALUE: usize = 4096;
const MAX_REPORT_COUNT: usize = 32;

fn bad(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn bounded(n: usize, max: usize) -> R<usize> {
    if n > max.min(i32::MAX as usize) {
        Err(ProtocolError::LengthExceedsLimit {
            len: n,
            max: max.min(i32::MAX as usize),
        })
    } else {
        Ok(n)
    }
}
fn start(r: &PacketReader<'_>) -> R<()> {
    bounded(r.remaining(), MAX_BODY).map(|_| ())
}
fn end(r: &PacketReader<'_>, id: i32) -> R<()> {
    if r.is_empty() {
        Ok(())
    } else {
        Err(ProtocolError::TrailingBytes {
            packet_id: id,
            remaining: r.remaining(),
        })
    }
}
fn atomic(b: &mut BytesMut, f: impl FnOnce(&mut PacketWriter<'_>) -> R<()>) -> R<()> {
    let mut tmp = BytesMut::new();
    f(&mut PacketWriter::new(&mut tmp))?;
    bounded(tmp.len(), MAX_BODY)?;
    b.extend_from_slice(&tmp);
    Ok(())
}
// Local canonical length admission; Java may accept some noncanonical
// VarInts. Fixed BE ping/pong are not VarInt. Reject malformed high bits.
fn var(r: &mut PacketReader<'_>) -> R<i32> {
    let mut v = 0u32;
    for i in 0..5 {
        let b = r.read_u8()?;
        if i == 4 && b & 0xf0 != 0 {
            return Err(ProtocolError::VarIntTooLong);
        }
        v |= u32::from(b & 127) << (7 * i);
        if b & 128 == 0 {
            if i > 0 && b == 0 {
                return Err(bad("noncanonical VarInt", -1));
            }
            return Ok(v as i32);
        }
    }
    Err(ProtocolError::VarIntTooLong)
}
fn len(r: &mut PacketReader<'_>, max: usize) -> R<usize> {
    let n = var(r)?;
    if n < 0 {
        Err(ProtocolError::NegativeLength(n))
    } else {
        bounded(n as usize, max)
    }
}
fn count(w: &mut PacketWriter<'_>, n: usize, max: usize) -> R<()> {
    w.write_varint(bounded(n, max)? as i32);
    Ok(())
}
fn get_utf(r: &mut PacketReader<'_>, max: usize) -> R<String> {
    let n = len(r, max * 3)?;
    let b = r.read_bytes(n)?;
    let s = std::str::from_utf8(b)?;
    if s.encode_utf16().count() > max {
        return Err(ProtocolError::StringTooLong {
            len: n,
            max: max * 3,
            max_chars: max,
        });
    }
    Ok(s.to_owned())
}
fn put_utf(w: &mut PacketWriter<'_>, s: &str, max: usize) -> R<()> {
    if s.len() > max * 3 || s.encode_utf16().count() > max {
        return Err(ProtocolError::StringTooLong {
            len: s.len(),
            max: max * 3,
            max_chars: max,
        });
    }
    count(w, s.len(), max * 3)?;
    w.write_slice(s.as_bytes());
    Ok(())
}
fn get_id(r: &mut PacketReader<'_>) -> R<Identifier> {
    Identifier::parse(&get_utf(r, MAX_UTF)?)
}
fn put_id(w: &mut PacketWriter<'_>, id: &Identifier) -> R<()> {
    put_utf(w, id.as_str(), MAX_UTF)
}
fn tail(r: &mut PacketReader<'_>, max: usize) -> R<Vec<u8>> {
    let n = bounded(r.remaining(), max)?;
    Ok(r.read_bytes(n)?.to_vec())
}
fn strict_bool(r: &mut PacketReader<'_>) -> R<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        x => Err(bad("bool", i32::from(x))),
    }
}

// Clock/phase dispatch and responses must correlate with exact native
// connection/direction/state generation. No unsolicited cookie request or
// client storage inferred from this codec.
pub struct ClientboundCookieRequest {
    pub key: Identifier,
}
impl ClientboundCookieRequest {
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        start(r)?;
        let key = get_id(r)?;
        end(r, play::clientbound::COOKIE_REQUEST)?;
        Ok(Self { key })
    }
}
impl ClientboundPacket for ClientboundCookieRequest {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::COOKIE_REQUEST;
    fn encode(&self, b: &mut BytesMut) -> R<()> {
        atomic(b, |w| put_id(w, &self.key))
    }
}

// 26.3 nested server JAR: StoreCookie.<clinit> @16 sipush 5120,
// @19 ByteBufCodecs.byteArray; ByteBufCodecs$11 delegates to the bounded
// FriendlyByteBuf byte-array helpers (VarInt length + exact bytes).
// This is only the packet codec; cookie storage and use remain native.
pub struct CookiePayload {
    value: Vec<u8>,
}
impl CookiePayload {
    pub fn new_checked(value: &[u8]) -> R<Self> {
        bounded(value.len(), MAX_COOKIE_VALUE)?;
        Ok(Self {
            value: value.to_vec(),
        })
    }
    fn read(r: &mut PacketReader<'_>) -> R<Self> {
        let n = len(r, MAX_COOKIE_VALUE)?;
        Self::new_checked(r.read_bytes(n)?)
    }
    pub fn value(&self) -> &[u8] {
        &self.value
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> R<()> {
        count(w, self.value.len(), MAX_COOKIE_VALUE)?;
        w.write_slice(&self.value);
        Ok(())
    }
}
pub struct ClientboundStoreCookie {
    pub key: Identifier,
    pub payload: CookiePayload,
}
impl ClientboundStoreCookie {
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        start(r)?;
        let key = get_id(r)?;
        let payload = CookiePayload::read(r)?;
        end(r, Self::PACKET_ID)?;
        Ok(Self { key, payload })
    }
}
impl ClientboundPacket for ClientboundStoreCookie {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::STORE_COOKIE;
    fn encode(&self, b: &mut BytesMut) -> R<()> {
        atomic(b, |w| {
            put_id(w, &self.key)?;
            self.payload.write(w)
        })
    }
}

// ClientboundCustomPayloadPacket.GAMEPLAY_STREAM_CODEC installs
// BrandPayload (FriendlyByteBuf.readUtf/writeUtf) and a bounded discarded
// fallback for unknown identifiers, with no extra outer length prefix.
// Preserve plugin-channel data as an envelope; actual native dispatch
// still authorizes any additional channel semantics separately.
pub struct ClientboundCustomPayload {
    pub channel: Identifier,
    pub data: Vec<u8>,
}
impl ClientboundCustomPayload {
    fn validate(channel: &Identifier, data: &[u8]) -> R<()> {
        bounded(data.len(), MAX_CUSTOM_PAYLOAD)?;
        if channel.as_str() == "minecraft:brand" {
            let mut nested = PacketReader::new(data);
            get_utf(&mut nested, MAX_UTF)?;
            end(&nested, play::clientbound::CUSTOM_PAYLOAD)?;
        }
        Ok(())
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        start(r)?;
        let channel = get_id(r)?;
        let data = tail(r, MAX_CUSTOM_PAYLOAD)?;
        Self::validate(&channel, &data)?;
        end(r, play::clientbound::CUSTOM_PAYLOAD)?;
        Ok(Self { channel, data })
    }
}
impl ClientboundPacket for ClientboundCustomPayload {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::CUSTOM_PAYLOAD;
    fn encode(&self, b: &mut BytesMut) -> R<()> {
        atomic(b, |w| {
            Self::validate(&self.channel, &self.data)?;
            put_id(w, &self.channel)?;
            w.write_slice(&self.data);
            Ok(())
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientboundPing {
    pub id: i32,
}
impl ClientboundPing {
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        start(r)?;
        let id = r.read_i32()?;
        end(r, play::clientbound::PING)?;
        Ok(Self { id })
    }
}
impl ClientboundPacket for ClientboundPing {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::PING;
    fn encode(&self, b: &mut BytesMut) -> R<()> {
        atomic(b, |w| {
            w.write_i32(self.id);
            Ok(())
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientboundPongResponse {
    pub time: i64,
}
impl ClientboundPongResponse {
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        start(r)?;
        let time = r.read_i64()?;
        end(r, play::clientbound::PONG_RESPONSE)?;
        Ok(Self { time })
    }
}
impl ClientboundPacket for ClientboundPongResponse {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::PONG_RESPONSE;
    fn encode(&self, b: &mut BytesMut) -> R<()> {
        atomic(b, |w| {
            w.write_i64(self.time);
            Ok(())
        })
    }
}

// Unit codec. StartConfiguration terminal marker; native transport controls
// phase transition/ack/fences, not a direct state mutation in body codec.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClientboundStartConfiguration;
impl ClientboundStartConfiguration {
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        end(r, play::clientbound::START_CONFIGURATION)?;
        Ok(Self)
    }
}
impl ClientboundPacket for ClientboundStartConfiguration {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::START_CONFIGURATION;
    fn encode(&self, _: &mut BytesMut) -> R<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClientboundLowDiskSpaceWarning;
impl ClientboundLowDiskSpaceWarning {
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        end(r, play::clientbound::LOW_DISK_SPACE_WARNING)?;
        Ok(Self)
    }
}
impl ClientboundPacket for ClientboundLowDiskSpaceWarning {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::LOW_DISK_SPACE_WARNING;
    fn encode(&self, _: &mut BytesMut) -> R<()> {
        Ok(())
    }
}

// ServerData.<clinit> @0 trusted context-free Component, @8 BYTE_ARRAY
// with optional bootstrap mapping; exact bool + length-prefixed icon.
// Literal network-NBT Component is implemented. Rich DFU Component still
// requires shared semantic codec; it is rejected rather than guessed.
pub struct ClientboundServerData {
    pub motd: MapNameWire,
    pub icon_bytes: Option<Vec<u8>>,
}
impl ClientboundServerData {
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        start(r)?;
        let motd = MapNameWire::read_literal(r)?;
        let icon_bytes = if strict_bool(r)? {
            let n = len(r, MAX_ICON_VALUE)?;
            Some(r.read_bytes(n)?.to_vec())
        } else {
            None
        };
        end(r, Self::PACKET_ID)?;
        Ok(Self { motd, icon_bytes })
    }
    pub fn encoded_motd(&self) -> &[u8] {
        self.motd.as_bytes()
    }
    pub fn icon_bytes(&self) -> Option<&[u8]> {
        self.icon_bytes.as_deref()
    }
}
impl ClientboundPacket for ClientboundServerData {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SERVER_DATA;
    fn encode(&self, b: &mut BytesMut) -> R<()> {
        atomic(b, |w| {
            self.motd.put_literal(w)?;
            w.write_bool(self.icon_bytes.is_some());
            if let Some(v) = &self.icon_bytes {
                count(w, v.len(), MAX_ICON_VALUE)?;
                w.write_slice(v);
            }
            Ok(())
        })
    }
}

// ServerLinks.<clinit> @13 KnownLinkType, @16 trusted context-free
// Component, @19 Either, @25 list UntrustedEntry. Either left=true.
// UntrustedEntry bootstrap getters type then link string. Known enum
// mapping is current 26.3 0..9; custom literal Component is supported.
// No URL is fetched, opened, resolved, or marked trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum KnownLinkType {
    BugReport = 0,
    CommunityGuidelines = 1,
    Support = 2,
    Status = 3,
    Feedback = 4,
    Community = 5,
    Website = 6,
    Forums = 7,
    News = 8,
    Announcements = 9,
}
impl KnownLinkType {
    fn read(r: &mut PacketReader<'_>) -> R<Self> {
        Ok(match var(r)? {
            0 => Self::BugReport,
            1 => Self::CommunityGuidelines,
            2 => Self::Support,
            3 => Self::Status,
            4 => Self::Feedback,
            5 => Self::Community,
            6 => Self::Website,
            7 => Self::Forums,
            8 => Self::News,
            9 => Self::Announcements,
            v => return Err(bad("KnownLinkType", v)),
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerLinkLabel {
    Known(KnownLinkType),
    CustomLiteral(MapNameWire),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerLinkWire {
    pub label: ServerLinkLabel,
    pub link: String,
}
pub struct ClientboundServerLinks {
    pub links: Vec<ServerLinkWire>,
}
const MAX_LINKS: usize = 1024; // local body/allocation bound
impl ClientboundServerLinks {
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        start(r)?;
        let n = len(r, MAX_LINKS)?;
        bounded(n, r.remaining())?;
        let mut links = Vec::with_capacity(n.min(128));
        for _ in 0..n {
            let label = if strict_bool(r)? {
                ServerLinkLabel::Known(KnownLinkType::read(r)?)
            } else {
                ServerLinkLabel::CustomLiteral(MapNameWire::read_literal(r)?)
            };
            links.push(ServerLinkWire {
                label,
                link: get_utf(r, MAX_UTF)?,
            });
        }
        end(r, Self::PACKET_ID)?;
        Ok(Self { links })
    }
}
impl ClientboundPacket for ClientboundServerLinks {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SERVER_LINKS;
    fn encode(&self, b: &mut BytesMut) -> R<()> {
        atomic(b, |w| {
            count(w, self.links.len(), MAX_LINKS)?;
            for entry in &self.links {
                match &entry.label {
                    ServerLinkLabel::Known(v) => {
                        w.write_bool(true);
                        w.write_varint(*v as i32);
                    }
                    ServerLinkLabel::CustomLiteral(v) => {
                        w.write_bool(false);
                        v.put_literal(w)?;
                    }
                }
                put_utf(w, &entry.link, MAX_UTF)?;
                bounded(w.inner_mut().len(), MAX_BODY)?;
            }
            Ok(())
        })
    }
}

// CustomReportDetails.<clinit> key stringUtf8(128), value stringUtf8(4096),
// map maximum 32. VarInt-prefixed entry count via provided collection wire
// contract (nested map helper not disassembled); local duplicate rejection.
// Do not sort or include secrets/internal crash dumps in client-visible map.
pub struct ClientboundCustomReportDetails {
    pub details: Vec<(String, String)>,
}
impl ClientboundCustomReportDetails {
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        start(r)?;
        let n = len(r, MAX_REPORT_COUNT)?;
        let mut details = Vec::with_capacity(n);
        let mut keys = BTreeSet::new();
        for _ in 0..n {
            let k = get_utf(r, MAX_REPORT_KEY)?;
            if !keys.insert(k.clone()) {
                return Err(bad("duplicate report key", -1));
            }
            let v = get_utf(r, MAX_REPORT_VALUE)?;
            details.push((k, v));
        }
        end(r, play::clientbound::CUSTOM_REPORT_DETAILS)?;
        Ok(Self { details })
    }
}
impl ClientboundPacket for ClientboundCustomReportDetails {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::CUSTOM_REPORT_DETAILS;
    fn encode(&self, b: &mut BytesMut) -> R<()> {
        atomic(b, |w| {
            count(w, self.details.len(), MAX_REPORT_COUNT)?;
            let mut keys = BTreeSet::new();
            for (k, v) in &self.details {
                if !keys.insert(k.as_str()) {
                    return Err(bad("duplicate report key", -1));
                }
                put_utf(w, k, MAX_REPORT_KEY)?;
                put_utf(w, v, MAX_REPORT_VALUE)?;
                bounded(w.inner_mut().len(), MAX_BODY)?;
            }
            Ok(())
        })
    }
}

// PostEffects <clinit> Identifier.STREAM_CODEC then ByteBufCodecs.list().
// Count VarInt via provided collection convention. Local 64 limit is not
// established Java default; preserve caller order and duplicate identifiers.
pub struct ClientboundPostEffects {
    pub effects: Vec<Identifier>,
}
impl ClientboundPostEffects {
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        start(r)?;
        let n = len(r, MAX_POST_EFFECTS)?;
        let mut effects = Vec::with_capacity(n);
        for _ in 0..n {
            effects.push(get_id(r)?);
        }
        end(r, play::clientbound::POST_EFFECTS)?;
        Ok(Self { effects })
    }
}
impl ClientboundPacket for ClientboundPostEffects {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::POST_EFFECTS;
    fn encode(&self, b: &mut BytesMut) -> R<()> {
        atomic(b, |w| {
            count(w, self.effects.len(), MAX_POST_EFFECTS)?;
            for e in &self.effects {
                put_id(w, e)?;
                bounded(w.inner_mut().len(), MAX_BODY)?;
            }
            Ok(())
        })
    }
}

// Integration: exact 11 generated Play IDs; avoid competing dispatch of
// same IDs from previously proposed login_config_ext/play_session_meta.
// Consolidate actual common nested binding with config_ext before use.
// Native authorization must correlate cookie id/key and request session
// (ordinary cookie data only, no credential logging), allowed custom
// channel and packet direction, ping/pong generation, StartConfiguration
// terminal transport/ack, safe UI links/report/MOTD metadata and resource
// post-effect permissions. Opt-in/native transfer and URL handling are
// separate; no transfer/URL execution in this module.

#[cfg(test)]
mod tests {
    use super::*;
    fn id(s: &str) -> Identifier {
        Identifier::parse(s).unwrap()
    }
    fn enc<T: ClientboundPacket>(v: &T) -> BytesMut {
        let mut b = BytesMut::new();
        v.encode(&mut b).unwrap();
        b
    }
    #[test]
    fn cookie_request_roundtrip() {
        let p = ClientboundCookieRequest {
            key: id("test:fixture"),
        };
        let b = enc(&p);
        let d = ClientboundCookieRequest::decode_body(&mut PacketReader::new(&b)).unwrap();
        assert_eq!(d.key.as_str(), p.key.as_str());
        assert_eq!(enc(&d), b);
    }
    #[test]
    fn store_cookie_26_3_exact_payload_bound() {
        let payload = CookiePayload::new_checked(&[0x12, 0x34]).unwrap();
        let p = ClientboundStoreCookie {
            key: id("test:fixture"),
            payload,
        };
        let b = enc(&p);
        assert_eq!(
            &b[..],
            &[
                12, b't', b'e', b's', b't', b':', b'f', b'i', b'x', b't', b'u', b'r', b'e', 2,
                0x12, 0x34
            ]
        );
        let d = ClientboundStoreCookie::decode_body(&mut PacketReader::new(&b)).unwrap();
        assert_eq!(d.payload.value(), &[0x12, 0x34]);
        assert_eq!(enc(&d), b);
        for cut in 0..b.len() {
            assert!(
                ClientboundStoreCookie::decode_body(&mut PacketReader::new(&b[..cut])).is_err()
            );
        }
        let mut trailing = b.clone();
        trailing.extend_from_slice(&[0]);
        assert!(ClientboundStoreCookie::decode_body(&mut PacketReader::new(&trailing)).is_err());
        for n in [0, 5120] {
            let p = ClientboundStoreCookie {
                key: id("test:fixture"),
                payload: CookiePayload::new_checked(&vec![7; n]).unwrap(),
            };
            let b = enc(&p);
            assert_eq!(
                ClientboundStoreCookie::decode_body(&mut PacketReader::new(&b))
                    .unwrap()
                    .payload
                    .value()
                    .len(),
                n
            );
        }
        assert!(CookiePayload::new_checked(&[0; 5121]).is_err());
        let mut bad = BytesMut::new();
        let mut w = PacketWriter::new(&mut bad);
        put_id(&mut w, &id("test:fixture")).unwrap();
        w.write_varint(5121);
        assert!(ClientboundStoreCookie::decode_body(&mut PacketReader::new(&bad)).is_err());
    }
    #[test]
    fn custom_payload_no_extra_length() {
        let p = ClientboundCustomPayload {
            channel: id("test:data"),
            data: vec![0xff, 0, 0x7f],
        };
        let b = enc(&p);
        let mut r = PacketReader::new(&b);
        assert_eq!(get_id(&mut r).unwrap().as_str(), "test:data");
        assert_eq!(r.remaining_slice(), p.data.as_slice());
        let d = ClientboundCustomPayload::decode_body(&mut PacketReader::new(&b)).unwrap();
        assert_eq!(enc(&d), b);
    }
    #[test]
    fn ping_fixed_big_endian() {
        let p = ClientboundPing { id: -12345 };
        let b = enc(&p);
        assert_eq!(&b[..], &p.id.to_be_bytes());
        assert_eq!(
            ClientboundPing::decode_body(&mut PacketReader::new(&b)).unwrap(),
            p
        );
    }
    #[test]
    fn pong_response_fixed_big_endian() {
        let p = ClientboundPongResponse { time: i64::MIN + 9 };
        let b = enc(&p);
        assert_eq!(&b[..], &p.time.to_be_bytes());
        assert_eq!(
            ClientboundPongResponse::decode_body(&mut PacketReader::new(&b)).unwrap(),
            p
        );
    }
    #[test]
    fn start_configuration_unit() {
        let b = enc(&ClientboundStartConfiguration);
        assert!(b.is_empty());
        assert_eq!(
            ClientboundStartConfiguration::decode_body(&mut PacketReader::new(&b)).unwrap(),
            ClientboundStartConfiguration
        );
        assert!(ClientboundStartConfiguration::decode_body(&mut PacketReader::new(&[0])).is_err());
    }
    #[test]
    fn server_data_literal_and_optional_roundtrip() {
        for icon in [None, Some(vec![1, 2])] {
            let p = ClientboundServerData {
                motd: MapNameWire::literal("x").unwrap(),
                icon_bytes: icon.clone(),
            };
            let b = enc(&p);
            let expected: &[u8] = if icon.is_some() {
                &[8, 0, 1, b'x', 1, 2, 1, 2]
            } else {
                &[8, 0, 1, b'x', 0]
            };
            assert_eq!(&b[..], expected);
            let d = ClientboundServerData::decode_body(&mut PacketReader::new(&b)).unwrap();
            assert_eq!(d.encoded_motd(), &[8, 0, 1, b'x']);
            assert_eq!(d.icon_bytes(), icon.as_deref());
            assert_eq!(enc(&d), b);
            for cut in 0..b.len() {
                assert!(
                    ClientboundServerData::decode_body(&mut PacketReader::new(&b[..cut])).is_err()
                );
            }
        }
        assert!(ClientboundServerData::decode_body(&mut PacketReader::new(&[8, 0, 0, 2])).is_err());
    }
    #[test]
    fn server_links_known_and_literal() {
        let p = ClientboundServerLinks {
            links: vec![
                ServerLinkWire {
                    label: ServerLinkLabel::Known(KnownLinkType::Website),
                    link: "x".into(),
                },
                ServerLinkWire {
                    label: ServerLinkLabel::CustomLiteral(MapNameWire::literal("y").unwrap()),
                    link: "z".into(),
                },
            ],
        };
        let b = enc(&p);
        assert_eq!(&b[..], &[2, 1, 6, 1, b'x', 0, 8, 0, 1, b'y', 1, b'z']);
        let q = ClientboundServerLinks::decode_body(&mut PacketReader::new(&b)).unwrap();
        assert_eq!(q.links, p.links);
        assert_eq!(enc(&q), b);
        for cut in 0..b.len() {
            assert!(
                ClientboundServerLinks::decode_body(&mut PacketReader::new(&b[..cut])).is_err()
            );
        }
        assert!(
            ClientboundServerLinks::decode_body(&mut PacketReader::new(&[1, 1, 10, 0])).is_err()
        );
        assert!(
            ClientboundServerLinks::decode_body(&mut PacketReader::new(&[1, 2, 0, 0])).is_err()
        );
        let mut extra = b.clone();
        extra.extend_from_slice(&[0]);
        assert!(ClientboundServerLinks::decode_body(&mut PacketReader::new(&extra)).is_err());
    }
    #[test]
    fn report_details_roundtrip_and_limits() {
        let p = ClientboundCustomReportDetails {
            details: vec![
                ("test-key".into(), "fixture".into()),
                ("z".into(), "😀".repeat(20)),
            ],
        };
        let b = enc(&p);
        let d = ClientboundCustomReportDetails::decode_body(&mut PacketReader::new(&b)).unwrap();
        assert_eq!(d.details, p.details);
        assert_eq!(enc(&d), b);
        let p = ClientboundCustomReportDetails {
            details: vec![("😀".repeat(65), "v".into())],
        };
        assert!(p.encode(&mut BytesMut::new()).is_err());
        let p = ClientboundCustomReportDetails {
            details: vec![("k".into(), "v".into()), ("k".into(), "w".into())],
        };
        let mut b = BytesMut::from(&[7][..]);
        assert!(p.encode(&mut b).is_err());
        assert_eq!(&b[..], &[7]);
    }
    #[test]
    fn low_disk_warning_unit() {
        let b = enc(&ClientboundLowDiskSpaceWarning);
        assert!(b.is_empty());
        assert_eq!(
            ClientboundLowDiskSpaceWarning::decode_body(&mut PacketReader::new(&b)).unwrap(),
            ClientboundLowDiskSpaceWarning
        );
    }
    #[test]
    fn post_effects_order_and_limits() {
        let p = ClientboundPostEffects {
            effects: vec![id("test:a"), id("test:b"), id("test:a")],
        };
        let b = enc(&p);
        let d = ClientboundPostEffects::decode_body(&mut PacketReader::new(&b)).unwrap();
        assert_eq!(enc(&d), b);
        assert!(ClientboundPostEffects::decode_body(&mut PacketReader::new(&[65])).is_err());
    }
    #[test]
    fn generated_protocol_777_ids() {
        assert_eq!(
            [
                ClientboundCookieRequest::PACKET_ID,
                ClientboundStoreCookie::PACKET_ID,
                ClientboundCustomPayload::PACKET_ID,
                ClientboundPing::PACKET_ID,
                ClientboundPongResponse::PACKET_ID,
                ClientboundStartConfiguration::PACKET_ID,
                ClientboundServerData::PACKET_ID,
                ClientboundServerLinks::PACKET_ID,
                ClientboundCustomReportDetails::PACKET_ID,
                ClientboundLowDiskSpaceWarning::PACKET_ID,
                ClientboundPostEffects::PACKET_ID
            ],
            [21, 122, 24, 62, 63, 120, 88, 140, 139, 51, 83]
        );
    }
}

#[cfg(test)]
mod s8i_wire_negative_tests {
    use super::*;
    use crate::packets::play_s2c_combat_effects::TrustedComponentWire;
    use crate::packets::play_s2c_world_blocks::SetSimulationDistance;

    #[test]
    fn s8i_play_s2c_rejects_truncated_and_oversized_frames() {
        let rich = b"\x0a\x08\x00\x04text\x00\x01A\x01\x00\x04bold\x01\x00";
        for cut in 0..rich.len() {
            assert!(MapNameWire::from_text_bytes(&rich[..cut]).is_err());
        }
        let mut trailing = rich.to_vec();
        trailing.push(0);
        assert!(MapNameWire::from_text_bytes(&trailing).is_err());
        // Wrong style type, unsupported interactive field, invalid color.
        for bad in [
            &b"\x0a\x08\x00\x04text\x00\x01A\x01\x00\x04bold\x02\x00"[..],
            &b"\x0a\x08\x00\x04text\x00\x01A\x0a\x00\x0bclick_event\x00\x00"[..],
            &b"\x0a\x08\x00\x04text\x00\x01A\x08\x00\x05color\x00\x03bad\x00"[..],
        ] {
            assert!(TrustedComponentWire::from_text_bytes(bad).is_err());
        }
        // A primitive NBT tag is allowed as a translation argument only.
        assert!(TrustedComponentWire::from_text_bytes(&[3, 0, 0, 0, 1]).is_err());
        // Complete valid-form list exceeding the nested Component byte cap.
        let mut huge = vec![9, 8, 0, 0, 0, 5];
        for _ in 0..5 {
            huge.extend_from_slice(&u16::MAX.to_be_bytes());
            huge.extend_from_slice(&vec![b'a'; u16::MAX as usize]);
        }
        assert!(MapNameWire::from_text_bytes(&huge).is_err());
        huge.push(0);
        assert!(ClientboundServerData::decode_body(&mut PacketReader::new(&huge)).is_err());
        assert!(
            ClientboundStoreCookie::decode_body(&mut PacketReader::new(b"\x01x\x81\x28")).is_err()
        );
        assert!(
            ClientboundCustomPayload::decode_body(&mut PacketReader::new(
                b"\x0fminecraft:brand\x81\x00a"
            ))
            .is_err()
        );
        assert!(
            SetSimulationDistance::decode_body(&mut PacketReader::new(&[128, 128, 128, 128, 16]))
                .is_err()
        );
    }
}
