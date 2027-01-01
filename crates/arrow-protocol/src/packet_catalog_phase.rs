#![forbid(unsafe_code)]

//! Pre-play packet inventory and bounded, local body/framing audit.
//!
//! An ID match or a Rust codec roundtrip is not Java codec parity, route
//! completeness, authentication, or a successful client session. The strict
//! matrix fails while required real adapters or typed counterpart codecs are
//! missing; the detailed report preserves partial evidence instead of hiding it.

use std::collections::{BTreeMap, BTreeSet};

use bytes::{Bytes, BytesMut};
use uuid::Uuid;

use crate::framing::PacketFramer;
use crate::generated;
use crate::nbt::{NbtCompound, NbtTag};
use crate::packets::{
    ClientboundPacket, DecodedServerbound, ServerboundPacket, config, config_ext,
    decode_serverbound, dialog, handshake, hud_audio, login, login_ext, status,
};
use crate::state::{PROTOCOL_VERSION, PacketDirection, ProtocolState};
use crate::types::{
    DEFAULT_MAX_STRING_CHARS, Identifier, PacketReader, PacketWriter, ProtocolError, ProtocolResult,
};

pub const PHASE_REPORT_SHA256: &str =
    "B5F5D616FB344043107ED4ADF243B046A9250D467083587F167C9BD799D2F008";
pub const PHASE_REPORT_RUN_ID: &str = "1e4dccfedab5161982c23c07";
// Digest values recorded by the pinned report, not a fresh JAR attestation.
pub const REPORT_RECORDED_JAR_SHA256: &str =
    "4508d006323f24fa02876310c192d739af56516eb259000ac50f0909a68c9a2d";
pub const REPORT_RECORDED_PACKETS_SHA256: &str =
    "2f0486311f18b7d3ec232028f3bff82c657d2f0240d2d65a3df40408db926886";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhasePacketDescriptor {
    pub state: ProtocolState,
    pub direction: &'static str,
    pub id: i32,
    pub name: &'static str,
    pub type_name: &'static str,
}

macro_rules! sb {
    ($ty:ty, $name:literal) => {
        PhasePacketDescriptor {
            state: <$ty as ServerboundPacket>::STATE,
            direction: "serverbound",
            id: <$ty as ServerboundPacket>::PACKET_ID,
            name: $name,
            type_name: stringify!($ty),
        }
    };
}

macro_rules! cb {
    ($ty:ty, $name:literal) => {
        PhasePacketDescriptor {
            state: <$ty as ClientboundPacket>::STATE,
            direction: "clientbound",
            id: <$ty as ClientboundPacket>::PACKET_ID,
            name: $name,
            type_name: stringify!($ty),
        }
    };
}

pub const PHASE_PACKETS: [PhasePacketDescriptor; 47] = [
    sb!(handshake::Intention, "minecraft:intention"),
    sb!(status::StatusRequest, "minecraft:status_request"),
    sb!(status::PingRequest, "minecraft:ping_request"),
    cb!(status::StatusResponse, "minecraft:status_response"),
    cb!(status::PongResponse, "minecraft:pong_response"),
    sb!(login::LoginHello, "minecraft:hello"),
    sb!(login::LoginKey, "minecraft:key"),
    sb!(
        login_ext::CustomQueryAnswer,
        "minecraft:custom_query_answer"
    ),
    sb!(login::LoginAcknowledged, "minecraft:login_acknowledged"),
    sb!(login_ext::CookieResponse, "minecraft:cookie_response"),
    cb!(login::LoginDisconnect, "minecraft:login_disconnect"),
    cb!(login::LoginEncryptionRequest, "minecraft:hello"),
    cb!(login::LoginFinished, "minecraft:login_finished"),
    cb!(login::LoginCompression, "minecraft:login_compression"),
    cb!(login_ext::CustomQuery, "minecraft:custom_query"),
    cb!(login_ext::CookieRequest, "minecraft:cookie_request"),
    sb!(config::ClientInformation, "minecraft:client_information"),
    sb!(
        config_ext::ServerboundCookieResponse,
        "minecraft:cookie_response"
    ),
    sb!(
        config_ext::ServerboundCustomPayload,
        "minecraft:custom_payload"
    ),
    sb!(
        config::ConfigurationAcknowledged,
        "minecraft:finish_configuration"
    ),
    sb!(config::ConfigKeepAliveC2S, "minecraft:keep_alive"),
    sb!(config_ext::ServerboundPong, "minecraft:pong"),
    sb!(config::ResourcePackResponse, "minecraft:resource_pack"),
    sb!(config::SelectKnownPacksC2S, "minecraft:select_known_packs"),
    sb!(config::CustomClickAction, "minecraft:custom_click_action"),
    sb!(
        config_ext::ServerboundAcceptCodeOfConduct,
        "minecraft:accept_code_of_conduct"
    ),
    cb!(
        config_ext::ClientboundCookieRequest,
        "minecraft:cookie_request"
    ),
    cb!(
        config_ext::ClientboundCustomPayload,
        "minecraft:custom_payload"
    ),
    cb!(config::ConfigDisconnect, "minecraft:disconnect"),
    cb!(
        config::FinishConfiguration,
        "minecraft:finish_configuration"
    ),
    cb!(config::ConfigKeepAliveS2C, "minecraft:keep_alive"),
    cb!(config_ext::ClientboundPing, "minecraft:ping"),
    cb!(config_ext::ClientboundResetChat, "minecraft:reset_chat"),
    cb!(config::RegistryData, "minecraft:registry_data"),
    cb!(
        hud_audio::ConfigResourcePackPop,
        "minecraft:resource_pack_pop"
    ),
    cb!(config::ResourcePackPush, "minecraft:resource_pack_push"),
    cb!(config_ext::ClientboundPostEffects, "minecraft:post_effects"),
    cb!(config_ext::ClientboundStoreCookie, "minecraft:store_cookie"),
    cb!(config_ext::ClientboundTransfer, "minecraft:transfer"),
    cb!(
        config::UpdateEnabledFeatures,
        "minecraft:update_enabled_features"
    ),
    cb!(config::UpdateTags, "minecraft:update_tags"),
    cb!(config::SelectKnownPacksS2C, "minecraft:select_known_packs"),
    cb!(
        config_ext::ClientboundCustomReportDetails,
        "minecraft:custom_report_details"
    ),
    cb!(config_ext::ClientboundServerLinks, "minecraft:server_links"),
    cb!(dialog::ConfigClearDialog, "minecraft:clear_dialog"),
    cb!(dialog::ConfigShowDialog, "minecraft:show_dialog"),
    cb!(
        config_ext::ClientboundCodeOfConduct,
        "minecraft:code_of_conduct"
    ),
];

struct Group {
    state: ProtocolState,
    direction: PacketDirection,
    // Pinned report order; index is the independently observed state-local ID.
    names: &'static [&'static str],
}
const GROUPS: [Group; 7] = [
    Group {
        state: ProtocolState::Handshake,
        direction: PacketDirection::Serverbound,
        names: &["minecraft:intention"],
    },
    Group {
        state: ProtocolState::Status,
        direction: PacketDirection::Serverbound,
        names: &["minecraft:status_request", "minecraft:ping_request"],
    },
    Group {
        state: ProtocolState::Status,
        direction: PacketDirection::Clientbound,
        names: &["minecraft:status_response", "minecraft:pong_response"],
    },
    Group {
        state: ProtocolState::Login,
        direction: PacketDirection::Serverbound,
        names: &[
            "minecraft:hello",
            "minecraft:key",
            "minecraft:custom_query_answer",
            "minecraft:login_acknowledged",
            "minecraft:cookie_response",
        ],
    },
    Group {
        state: ProtocolState::Login,
        direction: PacketDirection::Clientbound,
        names: &[
            "minecraft:login_disconnect",
            "minecraft:hello",
            "minecraft:login_finished",
            "minecraft:login_compression",
            "minecraft:custom_query",
            "minecraft:cookie_request",
        ],
    },
    Group {
        state: ProtocolState::Configuration,
        direction: PacketDirection::Serverbound,
        names: &[
            "minecraft:client_information",
            "minecraft:cookie_response",
            "minecraft:custom_payload",
            "minecraft:finish_configuration",
            "minecraft:keep_alive",
            "minecraft:pong",
            "minecraft:resource_pack",
            "minecraft:select_known_packs",
            "minecraft:custom_click_action",
            "minecraft:accept_code_of_conduct",
        ],
    },
    Group {
        state: ProtocolState::Configuration,
        direction: PacketDirection::Clientbound,
        names: &[
            "minecraft:cookie_request",
            "minecraft:custom_payload",
            "minecraft:disconnect",
            "minecraft:finish_configuration",
            "minecraft:keep_alive",
            "minecraft:ping",
            "minecraft:reset_chat",
            "minecraft:registry_data",
            "minecraft:resource_pack_pop",
            "minecraft:resource_pack_push",
            "minecraft:post_effects",
            "minecraft:store_cookie",
            "minecraft:transfer",
            "minecraft:update_enabled_features",
            "minecraft:update_tags",
            "minecraft:select_known_packs",
            "minecraft:custom_report_details",
            "minecraft:server_links",
            "minecraft:clear_dialog",
            "minecraft:show_dialog",
            "minecraft:code_of_conduct",
        ],
    },
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompiledIdOrigin {
    pub packets_report_loaded: bool,
    pub all_official_reports_loaded: bool,
}
pub fn compiled_id_origin() -> CompiledIdOrigin {
    CompiledIdOrigin {
        packets_report_loaded: generated::REPORTS_PACKETS_LOADED,
        all_official_reports_loaded: generated::FROM_OFFICIAL_REPORTS,
    }
}

pub fn verify_all_phase_packet_ids() -> Result<usize, String> {
    if PROTOCOL_VERSION != 777 {
        return Err("protocol version mismatch".into());
    }
    let mut visited = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut count = 0;
    for group in &GROUPS {
        for (expected_id, &expected_name) in group.names.iter().enumerate() {
            let direction = group.direction.as_report_key();
            let expected_id = i32::try_from(expected_id).map_err(|e| e.to_string())?;
            let mut hits = PHASE_PACKETS.iter().filter(|p| {
                p.state == group.state && p.direction == direction && p.name == expected_name
            });
            let packet = hits.next().ok_or_else(|| {
                format!(
                    "missing {} {direction} {expected_name}",
                    group.state.as_report_key()
                )
            })?;
            if hits.next().is_some()
                || packet.id != expected_id
                || !visited.insert((packet.state.as_report_key(), direction, packet.id))
                || !names.insert((packet.state.as_report_key(), direction, packet.name))
            {
                return Err(format!(
                    "non-bijective phase ID: {} {direction} {expected_name}",
                    group.state.as_report_key()
                ));
            }
            if generated::packet_id(group.state, group.direction, expected_name) != Some(packet.id)
                || generated::packet_name(group.state, group.direction, packet.id)
                    != Some(expected_name)
            {
                return Err(format!("compiled lookup mismatch: {expected_name}"));
            }
            count += 1;
        }
    }
    if count != PHASE_PACKETS.len() || count != 47 {
        return Err(format!(
            "expected 47 distinct pre-play packets, got {count}"
        ));
    }
    Ok(count)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum WireCoverage {
    TypedBodyRoundtrip,
    DirectionalWitness,
    OpaqueEnvelope,
    PartialBranches,
    BindingRequired,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DispatchProbe {
    NotApplicable,
    NotProbed,
    Typed,
    Unknown,
    Rejected,
    Mixed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WireChecks {
    pub body_samples: usize,
    pub raw_captures: usize,
    pub decoder_rejections: usize,
    pub boundary_rejections: usize,
    pub frame_roundtrips: usize,
    pub incomplete_frame_holds: usize,
    pub dispatch: DispatchProbe,
}

impl Default for WireChecks {
    fn default() -> Self {
        Self {
            body_samples: 0,
            raw_captures: 0,
            decoder_rejections: 0,
            boundary_rejections: 0,
            frame_roundtrips: 0,
            incomplete_frame_holds: 0,
            dispatch: DispatchProbe::NotProbed,
        }
    }
}

impl WireChecks {
    fn combine(&mut self, other: Self) {
        self.body_samples += other.body_samples;
        self.raw_captures += other.raw_captures;
        self.decoder_rejections += other.decoder_rejections;
        self.boundary_rejections += other.boundary_rejections;
        self.frame_roundtrips += other.frame_roundtrips;
        self.incomplete_frame_holds += other.incomplete_frame_holds;
        self.dispatch = match (self.dispatch, other.dispatch) {
            (DispatchProbe::NotProbed, probe) => probe,
            (probe, DispatchProbe::NotProbed) => probe,
            (a, b) if a == b => a,
            (_a, _b) => DispatchProbe::Mixed,
        };
    }
}

#[derive(Clone, Debug)]
pub struct PhaseWireCase {
    pub packet: PhasePacketDescriptor,
    pub coverage: WireCoverage,
    pub checks: WireChecks,
    pub note: &'static str,
}

#[derive(Clone, Debug)]
pub struct PhaseWireReport {
    pub compiled_id_origin: CompiledIdOrigin,
    pub cases: Vec<PhaseWireCase>,
    pub malformed_frame_rejections: usize,
}

impl PhaseWireReport {
    pub fn count(&self, coverage: WireCoverage) -> usize {
        self.cases
            .iter()
            .filter(|row| row.coverage == coverage)
            .count()
    }

    pub fn dispatch_count(&self, probe: DispatchProbe) -> usize {
        self.cases
            .iter()
            .filter(|row| row.checks.dispatch == probe)
            .count()
    }
}

fn label(p: PhasePacketDescriptor) -> String {
    format!(
        "{} {} {} ({})",
        p.state.as_report_key(),
        p.direction,
        p.name,
        p.id
    )
}
fn fail(p: PhasePacketDescriptor, message: &str) -> String {
    format!("{}: {message}", label(p))
}
fn protocol<T>(p: PhasePacketDescriptor, value: ProtocolResult<T>) -> Result<T, String> {
    // Only synthetic bounded fixtures enter this audit. Do not print body data.
    value.map_err(|_error| fail(p, "body or framing codec rejected its fixture"))
}
fn exact<T>(
    p: PhasePacketDescriptor,
    bytes: &[u8],
    decode: impl Fn(&mut PacketReader<'_>) -> ProtocolResult<T>,
) -> ProtocolResult<T> {
    let mut r = PacketReader::new(bytes);
    let value = decode(&mut r)?;
    if !r.is_empty() {
        return Err(ProtocolError::TrailingBytes {
            packet_id: p.id,
            remaining: r.remaining(),
        });
    }
    Ok(value)
}

fn probe_dispatch(p: PhasePacketDescriptor, body: &[u8]) -> DispatchProbe {
    if p.direction == "clientbound" {
        return DispatchProbe::NotApplicable;
    }
    // This is the local unified decoder, not the actual server session ingress.
    match decode_serverbound(p.state, p.id, Bytes::copy_from_slice(body)) {
        Err(_error) => DispatchProbe::Rejected,
        Ok(DecodedServerbound::Handshake(handshake::HandshakeServerbound::Unknown { .. })) => {
            DispatchProbe::Unknown
        }
        Ok(DecodedServerbound::Status(status::StatusServerbound::Unknown { .. })) => {
            DispatchProbe::Unknown
        }
        Ok(DecodedServerbound::Login(login::LoginServerbound::Unknown { .. })) => {
            DispatchProbe::Unknown
        }
        Ok(DecodedServerbound::Configuration(config::ConfigServerbound::Unknown { .. })) => {
            DispatchProbe::Unknown
        }
        Ok(DecodedServerbound::Handshake(_)) => DispatchProbe::Typed,
        Ok(DecodedServerbound::Status(_)) => DispatchProbe::Typed,
        Ok(DecodedServerbound::Login(_)) => DispatchProbe::Typed,
        Ok(DecodedServerbound::Configuration(_)) => DispatchProbe::Typed,
        Ok(DecodedServerbound::Play(_)) => DispatchProbe::Rejected,
    }
}

// A fragment of an incomplete stream is not a malformed complete frame.
// The real framer must return None without consuming the input.
fn frame_checks(
    p: PhasePacketDescriptor,
    body: &[u8],
    stats: &mut WireChecks,
) -> Result<(), String> {
    for threshold in [None, Some(1), Some(1024)] {
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(threshold);
        let mut encoded = BytesMut::new();
        protocol(p, framer.encode_raw(p.id, body, &mut encoded))?;
        if encoded.is_empty() {
            return Err(fail(p, "empty encoded frame"));
        }
        let mut incomplete = BytesMut::from(&encoded[..encoded.len() - 1]);
        let before = incomplete.clone();
        if protocol(p, framer.try_decode_frame(&mut incomplete))?.is_some() || incomplete != before
        {
            return Err(fail(p, "incomplete streaming frame was consumed"));
        }
        stats.incomplete_frame_holds += 1;
        let decoded = protocol(p, framer.try_decode_frame(&mut encoded))?
            .ok_or_else(|| fail(p, "complete frame not emitted"))?;
        if decoded.id != p.id || decoded.payload.as_ref() != body || !encoded.is_empty() {
            return Err(fail(p, "frame roundtrip or payload boundary mismatch"));
        }
        stats.frame_roundtrips += 1;
    }
    let probe = probe_dispatch(p, body);
    stats.dispatch = match stats.dispatch {
        DispatchProbe::NotProbed => probe,
        previous if previous == probe => previous,
        _previous => DispatchProbe::Mixed,
    };
    Ok(())
}

#[derive(Clone, Copy)]
enum Boundary {
    FixedOrLengthPrefixed,
    // Terminal opaque bytes or a recognized fallback branch. Proper prefixes
    // that include the mandatory prefix are not universally malformed.
    TailMayVary(usize),
}

fn rejection<T>(
    p: PhasePacketDescriptor,
    bytes: &[u8],
    decode: &impl Fn(&mut PacketReader<'_>) -> ProtocolResult<T>,
    stats: &mut WireChecks,
) -> Result<(), String> {
    let mut reader = PacketReader::new(bytes);
    match decode(&mut reader) {
        Err(_error) => stats.decoder_rejections += 1,
        Ok(_value) if !reader.is_empty() => stats.boundary_rejections += 1,
        Ok(_value) => return Err(fail(p, "malformed complete body accepted")),
    }
    Ok(())
}

fn check_boundaries<T>(
    p: PhasePacketDescriptor,
    body: &[u8],
    policy: Boundary,
    decode: &impl Fn(&mut PacketReader<'_>) -> ProtocolResult<T>,
    stats: &mut WireChecks,
) -> Result<(), String> {
    let prefix = match policy {
        Boundary::FixedOrLengthPrefixed => body.len(),
        Boundary::TailMayVary(tail) => body
            .len()
            .checked_sub(tail)
            .ok_or_else(|| fail(p, "fixture tail length mismatch"))?,
    };
    for len in 0..prefix {
        rejection(p, &body[..len], decode, stats)?;
    }
    if matches!(policy, Boundary::FixedOrLengthPrefixed) {
        let mut trailing = BytesMut::from(body);
        trailing.extend_from_slice(&[0]);
        rejection(p, &trailing, decode, stats)?;
    }
    Ok(())
}

fn pair<T>(
    p: PhasePacketDescriptor,
    value: &T,
    encode: impl Fn(&T, &mut BytesMut) -> ProtocolResult<()>,
    decode: impl Fn(&mut PacketReader<'_>) -> ProtocolResult<T>,
    policy: Boundary,
) -> Result<WireChecks, String> {
    let mut body = BytesMut::new();
    protocol(p, encode(value, &mut body))?;
    let decoded = protocol(p, exact(p, &body, &decode))?;
    let mut same = BytesMut::new();
    protocol(p, encode(&decoded, &mut same))?;
    if body != same {
        return Err(fail(p, "body re-encode differs"));
    }
    let mut stats = WireChecks {
        body_samples: 1,
        ..WireChecks::default()
    };
    check_boundaries(p, &body, policy, &decode, &mut stats)?;
    frame_checks(p, &body, &mut stats)?;
    Ok(stats)
}

fn decode_fixture<T: PartialEq>(
    p: PhasePacketDescriptor,
    body: &[u8],
    expected: &T,
    decode: impl Fn(&mut PacketReader<'_>) -> ProtocolResult<T>,
    policy: Boundary,
) -> Result<WireChecks, String> {
    if protocol(p, exact(p, body, &decode))? != *expected {
        return Err(fail(p, "decoded fixture fields differ"));
    }
    let mut stats = WireChecks {
        body_samples: 1,
        ..WireChecks::default()
    };
    check_boundaries(p, body, policy, &decode, &mut stats)?;
    frame_checks(p, body, &mut stats)?;
    Ok(stats)
}

struct Matrix {
    rows: BTreeMap<(&'static str, &'static str, i32), PhaseWireCase>,
}

impl Matrix {
    fn new() -> Self {
        Self {
            rows: BTreeMap::new(),
        }
    }
    fn add(
        &mut self,
        packet: PhasePacketDescriptor,
        coverage: WireCoverage,
        mut checks: WireChecks,
        note: &'static str,
    ) -> Result<(), String> {
        if !PHASE_PACKETS.contains(&packet) {
            return Err(fail(packet, "unknown matrix row"));
        }
        if packet.direction == "clientbound" && checks.dispatch == DispatchProbe::NotProbed {
            checks.dispatch = DispatchProbe::NotApplicable;
        }
        let key = (packet.state.as_report_key(), packet.direction, packet.id);
        if self
            .rows
            .insert(
                key,
                PhaseWireCase {
                    packet,
                    coverage,
                    checks,
                    note,
                },
            )
            .is_some()
        {
            return Err(fail(packet, "duplicate matrix row"));
        }
        Ok(())
    }
    fn finish(mut self) -> Result<PhaseWireReport, String> {
        let mut cases = Vec::new();
        for p in PHASE_PACKETS {
            let key = (p.state.as_report_key(), p.direction, p.id);
            cases.push(
                self.rows
                    .remove(&key)
                    .ok_or_else(|| fail(p, "matrix row missing"))?,
            );
        }
        if !self.rows.is_empty() || cases.len() != 47 {
            return Err("phase matrix cardinality mismatch".into());
        }
        let framer = PacketFramer::new();
        let mut malformed = BytesMut::from(&[0x80, 0x80, 0x80][..]);
        if framer.try_decode_frame(&mut malformed).is_ok() {
            return Err("framer accepted impossible VarInt21 length prefix".into());
        }
        Ok(PhaseWireReport {
            compiled_id_origin: compiled_id_origin(),
            cases,
            malformed_frame_rejections: 1,
        })
    }
}

// These directional readers are audit witnesses, not new registered
// ClientboundPacket decoders. Their IDs come from the actual encoder type.
fn witness_known_packs(r: &mut PacketReader<'_>) -> ProtocolResult<config::SelectKnownPacksS2C> {
    let value = config::SelectKnownPacksC2S::decode(r)?;
    Ok(config::SelectKnownPacksS2C { packs: value.packs })
}
fn witness_registry(r: &mut PacketReader<'_>) -> ProtocolResult<config::RegistryData> {
    let registry_id = r.read_identifier()?;
    let entries = r.read_vec(64, |reader| {
        let id = reader.read_identifier()?;
        let data = reader.read_option(NbtTag::decode_network)?;
        Ok(config::RegistryEntry { id, data })
    })?;
    Ok(config::RegistryData {
        registry_id,
        entries,
    })
}
fn witness_tags(r: &mut PacketReader<'_>) -> ProtocolResult<config::UpdateTags> {
    let registries = r.read_vec(64, |reader| {
        let registry_id = reader.read_identifier()?;
        let tags = reader.read_vec(64, |reader| {
            let name = reader.read_identifier()?;
            let entries = reader.read_vec(64, PacketReader::read_varint)?;
            Ok(config::TagEntry { name, entries })
        })?;
        Ok(config::RegistryTags { registry_id, tags })
    })?;
    Ok(config::UpdateTags { registries })
}
fn witness_features(r: &mut PacketReader<'_>) -> ProtocolResult<config::UpdateEnabledFeatures> {
    Ok(config::UpdateEnabledFeatures {
        features: r.read_vec(64, PacketReader::read_identifier)?,
    })
}
fn witness_resource_push(r: &mut PacketReader<'_>) -> ProtocolResult<config::ResourcePackPush> {
    Ok(config::ResourcePackPush {
        uuid: r.read_uuid()?,
        url: r.read_string(DEFAULT_MAX_STRING_CHARS)?,
        hash: r.read_string(config::ResourcePackPush::MAX_HASH_CHARS)?,
        forced: r.read_bool()?,
        prompt_message: r.read_option(NbtTag::decode_network)?,
    })
}
fn witness_disconnect(r: &mut PacketReader<'_>) -> ProtocolResult<config::ConfigDisconnect> {
    Ok(config::ConfigDisconnect {
        reason: NbtTag::decode_network(r)?,
    })
}
fn witness_finish(_r: &mut PacketReader<'_>) -> ProtocolResult<config::FinishConfiguration> {
    Ok(config::FinishConfiguration)
}
fn witness_keepalive(r: &mut PacketReader<'_>) -> ProtocolResult<config::ConfigKeepAliveS2C> {
    Ok(config::ConfigKeepAliveS2C { id: r.read_i64()? })
}
fn fixture_client_info(
    info: &config::ClientInformation,
    include_particle: bool,
) -> ProtocolResult<BytesMut> {
    let mut body = BytesMut::new();
    let mut w = PacketWriter::new(&mut body);
    w.write_string(&info.locale, 16)?;
    w.write_i8(info.view_distance);
    w.write_varint(info.chat_mode);
    w.write_bool(info.chat_colors);
    w.write_u8(info.displayed_skin_parts);
    w.write_varint(info.main_hand);
    w.write_bool(info.enable_text_filtering);
    w.write_bool(info.allow_server_listings);
    if include_particle {
        w.write_varint(info.particle_status);
    }
    Ok(body)
}

fn identifier(text: &str) -> Result<Identifier, String> {
    Identifier::parse(text).map_err(|_error| "invalid synthetic identifier".into())
}

pub fn phase_wire_matrix_report() -> Result<PhaseWireReport, String> {
    verify_all_phase_packet_ids()?;
    let mut matrix = Matrix::new();
    let fixed = Boundary::FixedOrLengthPrefixed;
    let typed = WireCoverage::TypedBodyRoundtrip;
    let directional = WireCoverage::DirectionalWitness;
    let partial = WireCoverage::PartialBranches;
    let test_id = identifier("example:phase_fixture")?;
    let uuid = Uuid::from_u128(17);

    // Handshake and status.
    let p = sb!(handshake::Intention, "minecraft:intention");
    let mut stats = WireChecks::default();
    for next_state in [
        handshake::IntentionNextState::Status,
        handshake::IntentionNextState::Login,
        handshake::IntentionNextState::Transfer,
    ] {
        let value = handshake::Intention {
            protocol_version: PROTOCOL_VERSION,
            server_address: "example.invalid".into(),
            server_port: 25565,
            next_state,
        };
        stats.combine(pair(
            p,
            &value,
            handshake::Intention::encode,
            handshake::Intention::decode,
            fixed,
        )?);
    }
    matrix.add(
        p,
        typed,
        stats,
        "three existing next-state variants; no connection",
    )?;

    let p = sb!(status::StatusRequest, "minecraft:status_request");
    matrix.add(
        p,
        typed,
        pair(
            p,
            &status::StatusRequest,
            status::StatusRequest::encode,
            status::StatusRequest::decode,
            fixed,
        )?,
        "empty unit; exact boundary enforced by audit",
    )?;
    let p = sb!(status::PingRequest, "minecraft:ping_request");
    matrix.add(
        p,
        typed,
        pair(
            p,
            &status::PingRequest { timestamp: -781 },
            status::PingRequest::encode,
            status::PingRequest::decode,
            fixed,
        )?,
        "signed fixed i64",
    )?;
    let p = cb!(status::StatusResponse, "minecraft:status_response");
    let response = protocol(
        p,
        status::StatusResponse::from_payload(&status::StatusPayload::new("phase fixture", 0, 1)),
    )?;
    matrix.add(
        p,
        typed,
        pair(
            p,
            &response,
            ClientboundPacket::encode,
            status::StatusResponse::decode,
            fixed,
        )?,
        "Rust JSON text body, not a server list observation",
    )?;
    let p = cb!(status::PongResponse, "minecraft:pong_response");
    matrix.add(
        p,
        typed,
        pair(
            p,
            &status::PongResponse { timestamp: -781 },
            ClientboundPacket::encode,
            status::PongResponse::decode,
            fixed,
        )?,
        "signed fixed i64",
    )?;

    // Login: all data below are synthetic body fixtures, not authentication.
    let p = sb!(login::LoginHello, "minecraft:hello");
    matrix.add(
        p,
        typed,
        pair(
            p,
            &login::LoginHello {
                username: "Fixture".into(),
                player_uuid: uuid,
            },
            login::LoginHello::encode,
            login::LoginHello::decode,
            fixed,
        )?,
        "UUID and bounded username",
    )?;
    let p = sb!(login::LoginKey, "minecraft:key");
    matrix.add(
        p,
        typed,
        pair(
            p,
            &login::LoginKey {
                shared_secret: vec![7, 8],
                verify_token: vec![9],
            },
            login::LoginKey::encode,
            login::LoginKey::decode,
            fixed,
        )?,
        "synthetic byte arrays only; no key verification or login",
    )?;
    let p = sb!(
        login_ext::CustomQueryAnswer,
        "minecraft:custom_query_answer"
    );
    let mut stats = WireChecks::default();
    for payload in [None, Some(Vec::new()), Some(vec![7, 8])] {
        let boundary = match &payload {
            None => fixed,
            Some(bytes) => Boundary::TailMayVary(bytes.len()),
        };
        let value = protocol(p, login_ext::CustomQueryAnswer::new(300, payload))?;
        stats.combine(pair(
            p,
            &value,
            login_ext::CustomQueryAnswer::encode_body,
            login_ext::CustomQueryAnswer::decode,
            boundary,
        )?);
    }
    // Independent literal writer-framing witnesses (transaction 1).
    for (wire, expected) in [
        (vec![1, 0], None),
        (vec![1, 1], Some(vec![])),
        (vec![1, 1, 7, 8], Some(vec![7, 8])),
    ] {
        let decoded = protocol(p, exact(p, &wire, login_ext::CustomQueryAnswer::decode))?;
        if decoded.payload() != expected.as_deref() {
            return Err(fail(p, "query nullable witness mismatch"));
        }
        let mut same = BytesMut::new();
        protocol(p, decoded.encode_body(&mut same))?;
        if same.as_ref() != wire.as_slice() {
            return Err(fail(p, "query canonical writer mismatch"));
        }
    }
    for malformed in [vec![1], vec![1, 2], vec![1, 0, 7]] {
        rejection(
            p,
            &malformed,
            &login_ext::CustomQueryAnswer::decode,
            &mut stats,
        )?;
    }
    matrix.add(p,partial,stats,"canonical nullable writer framing verified, terminal present channel schema and Java unknown-reader discard remain distinct")?;
    let p = sb!(login::LoginAcknowledged, "minecraft:login_acknowledged");
    matrix.add(
        p,
        typed,
        pair(
            p,
            &login::LoginAcknowledged,
            login::LoginAcknowledged::encode,
            login::LoginAcknowledged::decode,
            fixed,
        )?,
        "empty unit; no login state change",
    )?;
    let p = sb!(login_ext::CookieResponse, "minecraft:cookie_response");
    let mut stats = WireChecks::default();
    for payload in [None, Some(vec![]), Some(vec![5, 6])] {
        let value = protocol(p, login_ext::CookieResponse::new(test_id.clone(), payload))?;
        stats.combine(pair(
            p,
            &value,
            login_ext::CookieResponse::encode_body,
            login_ext::CookieResponse::decode,
            fixed,
        )?);
    }
    let head = b"\x03x:k";
    for (tail, expected) in [
        (vec![0], None),
        (vec![1, 0], Some(vec![])),
        (vec![1, 2, 5, 6], Some(vec![5, 6])),
    ] {
        let wire = [head.as_slice(), tail.as_slice()].concat();
        let value = protocol(p, exact(p, &wire, login_ext::CookieResponse::decode))?;
        if value.payload() != expected.as_deref() {
            return Err(fail(p, "login cookie witness mismatch"));
        }
        let mut same = BytesMut::new();
        protocol(p, value.encode_body(&mut same))?;
        if same.as_ref() != wire.as_slice() {
            return Err(fail(p, "login cookie witness encode mismatch"));
        }
    }
    for tail in [vec![2], vec![0, 1], vec![1, 0x81, 0x28], vec![1, 0x80, 0]] {
        rejection(
            p,
            &[head.as_slice(), tail.as_slice()].concat(),
            &login_ext::CookieResponse::decode,
            &mut stats,
        )?;
    }
    matrix.add(p,typed,stats,"official nullable bool and VarInt byteArray(5120), absent/present-empty/present; no authentication")?;

    let p = cb!(login::LoginDisconnect, "minecraft:login_disconnect");
    matrix.add(
        p,
        typed,
        pair(
            p,
            &login::LoginDisconnect::plain("fixture"),
            ClientboundPacket::encode,
            login::LoginDisconnect::decode,
            fixed,
        )?,
        "JSON reason",
    )?;
    let p = cb!(login::LoginEncryptionRequest, "minecraft:hello");
    let mut stats = WireChecks::default();
    for should_authenticate in [true, false] {
        stats.combine(pair(
            p,
            &login::LoginEncryptionRequest {
                server_id: String::new(),
                public_key: vec![1, 2, 3],
                verify_token: vec![4],
                should_authenticate,
            },
            ClientboundPacket::encode,
            login::LoginEncryptionRequest::decode,
            fixed,
        )?);
    }
    matrix.add(
        p,
        typed,
        stats,
        "synthetic fields and bool branches; no crypto or authentication",
    )?;
    let p = cb!(login::LoginFinished, "minecraft:login_finished");
    matrix.add(
        p,
        typed,
        pair(
            p,
            &login::LoginFinished::new(
                uuid,
                "Fixture".into(),
                vec![
                    login::GameProfileProperty {
                        name: "test".into(),
                        value: "a".into(),
                        signature: None,
                    },
                    login::GameProfileProperty {
                        name: "test2".into(),
                        value: "b".into(),
                        signature: Some("synthetic".into()),
                    },
                ],
                Uuid::from_u128(18),
            ),
            ClientboundPacket::encode,
            login::LoginFinished::decode,
            fixed,
        )?,
        "signature absent/present and session UUID fixture only",
    )?;
    let p = cb!(login::LoginCompression, "minecraft:login_compression");
    let mut stats = WireChecks::default();
    for threshold in [-1, 256] {
        stats.combine(pair(
            p,
            &login::LoginCompression { threshold },
            ClientboundPacket::encode,
            login::LoginCompression::decode,
            fixed,
        )?);
    }
    matrix.add(
        p,
        typed,
        stats,
        "signed threshold value; no real transition",
    )?;
    let p = cb!(login_ext::CustomQuery, "minecraft:custom_query");
    let empty = protocol(
        p,
        login_ext::CustomQuery::new(300, test_id.clone(), Vec::new()),
    )?;
    let stats = pair(
        p,
        &empty,
        ClientboundPacket::encode,
        login_ext::CustomQuery::decode_body,
        Boundary::TailMayVary(0),
    )?;
    // Actual Java reader discards unknown terminal channel bytes and the
    // DiscardedQueryPayload writer emits no bytes. Preserve outgoing extension
    // constructor capability, but do not claim a nonempty discard roundtrip.
    let raw = protocol(
        p,
        login_ext::CustomQuery::new(300, test_id.clone(), vec![2, 3, 4]),
    )?;
    let mut body = BytesMut::new();
    protocol(p, raw.encode(&mut body))?;
    let decoded = protocol(p, exact(p, &body, login_ext::CustomQuery::decode_body))?;
    if decoded.discarded_tail_len() != Some(3) || !decoded.payload().is_empty() {
        return Err(fail(p, "unknown login query tail was not discarded"));
    }
    let mut canonical = BytesMut::new();
    protocol(p, decoded.encode(&mut canonical))?;
    if canonical.as_ref() != &body[..body.len() - 3] {
        return Err(fail(p, "discarded query canonical writer mismatch"));
    }
    matrix.add(p,partial,stats,"actual unknown login query discards/normalizes tail; outgoing extension channel-specific writer requires native context")?;
    let p = cb!(login_ext::CookieRequest, "minecraft:cookie_request");
    matrix.add(
        p,
        typed,
        pair(
            p,
            &login_ext::CookieRequest {
                key: test_id.clone(),
            },
            ClientboundPacket::encode,
            login_ext::CookieRequest::decode_body,
            fixed,
        )?,
        "identifier only",
    )?;

    // Configuration serverbound.
    let p = sb!(config::ClientInformation, "minecraft:client_information");
    let info = config::ClientInformation {
        locale: "en_us".into(),
        view_distance: 9,
        chat_mode: 1,
        chat_colors: true,
        displayed_skin_parts: 3,
        main_hand: 1,
        enable_text_filtering: false,
        allow_server_listings: true,
        particle_status: 2,
    };
    let full = protocol(p, fixture_client_info(&info, true))?;
    let mut stats = decode_fixture(
        p,
        &full,
        &info,
        config::ClientInformation::decode,
        Boundary::TailMayVary(crate::types::varint_len(info.particle_status)),
    )?;
    let legacy = protocol(p, fixture_client_info(&info, false))?;
    let mut fallback = info.clone();
    fallback.particle_status = 0;
    stats.combine(decode_fixture(
        p,
        &legacy,
        &fallback,
        config::ClientInformation::decode,
        Boundary::TailMayVary(0),
    )?);
    matrix.add(
        p,
        directional,
        stats,
        "no paired encoder; current Rust accepts absent particle status, Java branch unverified",
    )?;

    let p = sb!(
        config_ext::ServerboundCookieResponse,
        "minecraft:cookie_response"
    );
    let mut stats = WireChecks::default();
    for value in [None, Some(vec![]), Some(vec![5, 6])] {
        let payload = value.map(config_ext::CookiePayload::new).transpose();
        let value = config_ext::ServerboundCookieResponse {
            key: test_id.clone(),
            payload: protocol(p, payload)?,
        };
        stats.combine(pair(
            p,
            &value,
            config_ext::ServerboundCookieResponse::encode_body,
            config_ext::ServerboundCookieResponse::decode,
            fixed,
        )?);
    }
    for tail in [vec![2], vec![0, 1], vec![1, 0x81, 0x28], vec![1, 0x80, 0]] {
        rejection(
            p,
            &[b"\x03x:k".as_slice(), tail.as_slice()].concat(),
            &config_ext::ServerboundCookieResponse::decode,
            &mut stats,
        )?;
    }
    matrix.add(p,typed,stats,"official nullable cookie both branches, VarInt byteArray(5120), malformed/prefix rejection")?;

    let p = sb!(
        config_ext::ServerboundCustomPayload,
        "minecraft:custom_payload"
    );
    let brand = protocol(
        p,
        config_ext::ServerboundCustomPayload::new_brand("vanilla".into()),
    )?;
    let mut stats = pair(
        p,
        &brand,
        config_ext::ServerboundCustomPayload::encode_body,
        config_ext::ServerboundCustomPayload::decode,
        fixed,
    )?;
    let vanilla = b"\x0fminecraft:brand\x07vanilla";
    let decoded = protocol(
        p,
        exact(p, vanilla, config_ext::ServerboundCustomPayload::decode),
    )?;
    if decoded.payload().brand() != Some("vanilla") {
        return Err(fail(p, "canonical brand witness mismatch"));
    }
    let mut encoded_brand = BytesMut::new();
    protocol(p, decoded.encode_body(&mut encoded_brand))?;
    if encoded_brand.as_ref() != vanilla {
        return Err(fail(p, "canonical brand writer mismatch"));
    }
    // Unknown vanilla channels are discarded; their canonical encoder
    // emits only identifier, NOT the arbitrary nonempty incoming tail.
    let body = b"\x03x:k\x05\x06";
    let discarded = protocol(
        p,
        exact(p, body, config_ext::ServerboundCustomPayload::decode),
    )?;
    if discarded.disposition() != config_ext::PayloadDisposition::DiscardOnly
        || discarded.payload().discarded_bytes() != 2
        || !discarded.payload().bytes().is_empty()
    {
        return Err(fail(p, "unknown payload was not discarded"));
    }
    let mut canonical = BytesMut::new();
    protocol(p, discarded.encode_body(&mut canonical))?;
    if canonical.as_ref() != b"\x03x:k" {
        return Err(fail(
            p,
            "unknown payload canonical writer did not discard tail",
        ));
    }
    let canonical = protocol(
        p,
        exact(p, &canonical, config_ext::ServerboundCustomPayload::decode),
    )?;
    stats.combine(pair(
        p,
        &canonical,
        config_ext::ServerboundCustomPayload::encode_body,
        config_ext::ServerboundCustomPayload::decode,
        Boundary::TailMayVary(0),
    )?);
    for invalid in [
        b"\x0fminecraft:brand".as_slice(),
        b"\x0fminecraft:brand\x00\x01",
        b"\x0fminecraft:brand\x01\xff",
    ] {
        rejection(
            p,
            invalid,
            &config_ext::ServerboundCustomPayload::decode,
            &mut stats,
        )?;
    }
    matrix.add(p,typed,stats,"registered Brand exact UTF8; unknown codec explicitly discards bounded tail and encodes canonical identifier-only, not replay")?;

    let p = sb!(
        config::ConfigurationAcknowledged,
        "minecraft:finish_configuration"
    );
    matrix.add(
        p,
        typed,
        pair(
            p,
            &config::ConfigurationAcknowledged,
            config::ConfigurationAcknowledged::encode,
            config::ConfigurationAcknowledged::decode,
            fixed,
        )?,
        "empty unit; no state advancement",
    )?;
    let p = sb!(config::ConfigKeepAliveC2S, "minecraft:keep_alive");
    let mut body = BytesMut::new();
    PacketWriter::new(&mut body).write_i64(-31);
    matrix.add(
        p,
        directional,
        decode_fixture(
            p,
            &body,
            &config::ConfigKeepAliveC2S { id: -31 },
            config::ConfigKeepAliveC2S::decode,
            fixed,
        )?,
        "decode-only i64 body",
    )?;
    let p = sb!(config_ext::ServerboundPong, "minecraft:pong");
    matrix.add(
        p,
        typed,
        pair(
            p,
            &config_ext::ServerboundPong { id: -71 },
            config_ext::ServerboundPong::encode_body,
            config_ext::ServerboundPong::decode,
            fixed,
        )?,
        "fixed signed i32",
    )?;
    let p = sb!(config::ResourcePackResponse, "minecraft:resource_pack");
    let mut stats = WireChecks::default();
    for status in [
        config::ResourcePackStatus::SuccessfullyLoaded,
        config::ResourcePackStatus::Declined,
        config::ResourcePackStatus::FailedDownload,
        config::ResourcePackStatus::Accepted,
        config::ResourcePackStatus::Downloaded,
        config::ResourcePackStatus::InvalidUrl,
        config::ResourcePackStatus::FailedReload,
        config::ResourcePackStatus::Discarded,
    ] {
        stats.combine(pair(
            p,
            &config::ResourcePackResponse { uuid, status },
            config::ResourcePackResponse::encode,
            config::ResourcePackResponse::decode,
            fixed,
        )?);
    }
    let mut invalid = BytesMut::new();
    let mut w = PacketWriter::new(&mut invalid);
    w.write_uuid(&uuid);
    w.write_varint(8);
    rejection(
        p,
        &invalid,
        &config::ResourcePackResponse::decode,
        &mut stats,
    )?;
    matrix.add(
        p,
        typed,
        stats,
        "all eight existing statuses and rejected out-of-range status",
    )?;
    let p = sb!(config::SelectKnownPacksC2S, "minecraft:select_known_packs");
    let mut stats = WireChecks::default();
    for packs in [Vec::new(), vec![config::KnownPack::minecraft_core_26_3()]] {
        stats.combine(pair(
            p,
            &config::SelectKnownPacksC2S { packs },
            config::SelectKnownPacksC2S::encode,
            config::SelectKnownPacksC2S::decode,
            fixed,
        )?);
    }
    matrix.add(p, typed, stats, "empty and populated list")?;
    let p = sb!(config::CustomClickAction, "minecraft:custom_click_action");
    let mut stats = WireChecks::default();
    for payload in [None, Some(NbtTag::String("fixture".into()))] {
        stats.combine(pair(
            p,
            &config::CustomClickAction {
                id: test_id.clone(),
                payload,
            },
            config::CustomClickAction::encode,
            config::CustomClickAction::decode,
            fixed,
        )?);
    }
    let mut malformed_nested = BytesMut::new();
    let mut w = PacketWriter::new(&mut malformed_nested);
    protocol(p, w.write_identifier(&test_id))?;
    // Optional NBT None marker followed by an extra byte inside the declared
    // nested payload. Outer byte consumption alone cannot detect this.
    protocol(p, w.write_prefixed_bytes(&[0, 1]))?;
    rejection(
        p,
        &malformed_nested,
        &config::CustomClickAction::decode,
        &mut stats,
    )?;
    matrix.add(
        p,
        typed,
        stats,
        "both optional branches and rejected nested trailing byte",
    )?;
    let p = sb!(
        config_ext::ServerboundAcceptCodeOfConduct,
        "minecraft:accept_code_of_conduct"
    );
    matrix.add(
        p,
        typed,
        pair(
            p,
            &config_ext::ServerboundAcceptCodeOfConduct,
            config_ext::ServerboundAcceptCodeOfConduct::encode_body,
            config_ext::ServerboundAcceptCodeOfConduct::decode,
            fixed,
        )?,
        "empty unit, no actual acceptance/session authorization",
    )?;

    // Configuration clientbound.
    let p = cb!(
        config_ext::ClientboundCookieRequest,
        "minecraft:cookie_request"
    );
    matrix.add(
        p,
        typed,
        pair(
            p,
            &config_ext::ClientboundCookieRequest {
                key: test_id.clone(),
            },
            ClientboundPacket::encode,
            config_ext::ClientboundCookieRequest::decode_body,
            fixed,
        )?,
        "identifier only",
    )?;
    let p = cb!(
        config_ext::ClientboundCustomPayload,
        "minecraft:custom_payload"
    );
    let brand = protocol(
        p,
        config_ext::ClientboundCustomPayload::new_brand("vanilla".into()),
    )?;
    let mut stats = pair(
        p,
        &brand,
        ClientboundPacket::encode,
        config_ext::ClientboundCustomPayload::decode_body,
        fixed,
    )?;
    let discarded = protocol(
        p,
        exact(
            p,
            b"\x03x:k\xaa\xbb",
            config_ext::ClientboundCustomPayload::decode_body,
        ),
    )?;
    if discarded.payload().discarded_bytes() != 2 || !discarded.payload().bytes().is_empty() {
        return Err(fail(p, "clientbound unknown payload was not discarded"));
    }
    let mut body = BytesMut::new();
    protocol(p, discarded.encode(&mut body))?;
    if body.as_ref() != b"\x03x:k" {
        return Err(fail(p, "clientbound discard canonical writer mismatch"));
    }
    let canonical = protocol(
        p,
        exact(p, &body, config_ext::ClientboundCustomPayload::decode_body),
    )?;
    stats.combine(pair(
        p,
        &canonical,
        ClientboundPacket::encode,
        config_ext::ClientboundCustomPayload::decode_body,
        Boundary::TailMayVary(0),
    )?);
    rejection(
        p,
        b"\x0fminecraft:brand\x00\x01",
        &config_ext::ClientboundCustomPayload::decode_body,
        &mut stats,
    )?;
    matrix.add(p,typed,stats,"official CONFIG_STREAM_CODEC registers Brand; unknown bounded payload discards and canonical writer emits only identifier")?;
    let p = cb!(config::ConfigDisconnect, "minecraft:disconnect");
    matrix.add(
        p,
        directional,
        pair(
            p,
            &config::ConfigDisconnect {
                reason: NbtTag::String("fixture".into()),
            },
            ClientboundPacket::encode,
            witness_disconnect,
            fixed,
        )?,
        "encode plus independent Network NBT reader",
    )?;
    let p = cb!(
        config::FinishConfiguration,
        "minecraft:finish_configuration"
    );
    matrix.add(
        p,
        directional,
        pair(
            p,
            &config::FinishConfiguration,
            ClientboundPacket::encode,
            witness_finish,
            fixed,
        )?,
        "encode-only empty unit; local witness rejects nonempty body",
    )?;
    let p = cb!(config::ConfigKeepAliveS2C, "minecraft:keep_alive");
    matrix.add(
        p,
        directional,
        pair(
            p,
            &config::ConfigKeepAliveS2C { id: -31 },
            ClientboundPacket::encode,
            witness_keepalive,
            fixed,
        )?,
        "encode plus fixed i64 reader",
    )?;
    let p = cb!(config_ext::ClientboundPing, "minecraft:ping");
    matrix.add(
        p,
        typed,
        pair(
            p,
            &config_ext::ClientboundPing { id: -71 },
            ClientboundPacket::encode,
            config_ext::ClientboundPing::decode_body,
            fixed,
        )?,
        "fixed signed i32",
    )?;
    let p = cb!(config_ext::ClientboundResetChat, "minecraft:reset_chat");
    matrix.add(
        p,
        typed,
        pair(
            p,
            &config_ext::ClientboundResetChat,
            ClientboundPacket::encode,
            config_ext::ClientboundResetChat::decode_body,
            fixed,
        )?,
        "empty unit",
    )?;
    let p = cb!(config::RegistryData, "minecraft:registry_data");
    let registry = config::RegistryData {
        registry_id: identifier("minecraft:worldgen/biome")?,
        entries: vec![
            config::RegistryEntry {
                id: test_id.clone(),
                data: None,
            },
            config::RegistryEntry {
                id: identifier("example:second")?,
                data: Some(NbtTag::Compound(
                    NbtCompound::new().with("example", NbtTag::Int(1)),
                )),
            },
        ],
    };
    matrix.add(
        p,
        directional,
        pair(
            p,
            &registry,
            ClientboundPacket::encode,
            witness_registry,
            fixed,
        )?,
        "encode plus bounded reader, both optional data branches; not registry semantics",
    )?;
    let p = cb!(
        hud_audio::ConfigResourcePackPop,
        "minecraft:resource_pack_pop"
    );
    let mut stats = WireChecks::default();
    for id in [None, Some(uuid)] {
        let value = hud_audio::ConfigResourcePackPop(hud_audio::ResourcePackPop { id });
        stats.combine(pair(
            p,
            &value,
            ClientboundPacket::encode,
            |reader| {
                hud_audio::ResourcePackPop::decode_body(reader)
                    .map(hud_audio::ConfigResourcePackPop)
            },
            fixed,
        )?);
    }
    matrix.add(
        p,
        typed,
        stats,
        "actual shared ResourcePackPop decoder and config wrapper encoder, absent/present",
    )?;
    let p = cb!(config::ResourcePackPush, "minecraft:resource_pack_push");
    let mut stats = WireChecks::default();
    for prompt_message in [None, Some(NbtTag::String("fixture".into()))] {
        let value = config::ResourcePackPush {
            uuid,
            url: "https://example.invalid/fixture.zip".into(),
            hash: "ab".repeat(20),
            forced: true,
            prompt_message,
        };
        stats.combine(pair(
            p,
            &value,
            ClientboundPacket::encode,
            witness_resource_push,
            fixed,
        )?);
    }
    matrix.add(
        p,
        directional,
        stats,
        "encode plus bounded field reader, optional prompt branches; no fetch",
    )?;
    let p = cb!(config_ext::ClientboundPostEffects, "minecraft:post_effects");
    let mut stats = WireChecks::default();
    for post_effects in [Vec::new(), vec![test_id.clone()]] {
        stats.combine(pair(
            p,
            &config_ext::ClientboundPostEffects { post_effects },
            ClientboundPacket::encode,
            config_ext::ClientboundPostEffects::decode_body,
            fixed,
        )?);
    }
    matrix.add(p, typed, stats, "empty and populated identifier list")?;
    let p = cb!(config_ext::ClientboundStoreCookie, "minecraft:store_cookie");
    let mut stats = WireChecks::default();
    for value in [vec![], vec![5, 6]] {
        let payload = protocol(p, config_ext::CookiePayload::new(value))?;
        stats.combine(pair(
            p,
            &config_ext::ClientboundStoreCookie {
                key: test_id.clone(),
                payload,
            },
            ClientboundPacket::encode,
            config_ext::ClientboundStoreCookie::decode_body,
            fixed,
        )?);
    }
    for tail in [vec![0x81, 0x28], vec![0x80, 0], vec![1, 5, 6]] {
        rejection(
            p,
            &[b"\x03x:k".as_slice(), tail.as_slice()].concat(),
            &config_ext::ClientboundStoreCookie::decode_body,
            &mut stats,
        )?;
    }
    matrix.add(
        p,
        typed,
        stats,
        "official ByteBufCodecs.byteArray(5120) VarInt byte-length with empty/present witnesses",
    )?;
    let p = cb!(config_ext::ClientboundTransfer, "minecraft:transfer");
    matrix.add(
        p,
        typed,
        pair(
            p,
            &config_ext::ClientboundTransfer {
                host: "example.invalid".into(),
                port: 25565,
            },
            ClientboundPacket::encode,
            config_ext::ClientboundTransfer::decode_body,
            fixed,
        )?,
        "synthetic host/port wire fields, no connection or transfer",
    )?;
    let p = cb!(
        config::UpdateEnabledFeatures,
        "minecraft:update_enabled_features"
    );
    matrix.add(
        p,
        directional,
        pair(
            p,
            &config::UpdateEnabledFeatures {
                features: vec![test_id.clone()],
            },
            ClientboundPacket::encode,
            witness_features,
            fixed,
        )?,
        "encode plus bounded identifier vector reader",
    )?;
    let p = cb!(config::UpdateTags, "minecraft:update_tags");
    let tags = config::UpdateTags {
        registries: vec![config::RegistryTags {
            registry_id: identifier("minecraft:item")?,
            tags: vec![config::TagEntry {
                name: test_id.clone(),
                entries: vec![0, 127, 128],
            }],
        }],
    };
    matrix.add(
        p,
        directional,
        pair(p, &tags, ClientboundPacket::encode, witness_tags, fixed)?,
        "encode plus nested list field reader, no registry assignment claim",
    )?;
    let p = cb!(config::SelectKnownPacksS2C, "minecraft:select_known_packs");
    matrix.add(
        p,
        directional,
        pair(
            p,
            &config::SelectKnownPacksS2C {
                packs: vec![config::KnownPack::minecraft_core_26_3()],
            },
            ClientboundPacket::encode,
            witness_known_packs,
            fixed,
        )?,
        "encode plus existing opposite-direction shared pack reader",
    )?;
    let p = cb!(
        config_ext::ClientboundCustomReportDetails,
        "minecraft:custom_report_details"
    );
    matrix.add(
        p,
        typed,
        pair(
            p,
            &config_ext::ClientboundCustomReportDetails {
                details: vec![("fixture".into(), "value".into())],
            },
            ClientboundPacket::encode,
            config_ext::ClientboundCustomReportDetails::decode_body,
            fixed,
        )?,
        "one bounded key/value pair, not reporting real diagnostics",
    )?;
    let p = cb!(config_ext::ClientboundServerLinks, "minecraft:server_links");
    let mut stats = WireChecks::default();
    for entries in [
        vec![],
        vec![
            config_ext::ServerLinkEntry {
                kind: config_ext::ServerLinkKind::Known(config_ext::KnownLinkType::Website),
                link: "https://example.invalid".into(),
            },
            config_ext::ServerLinkEntry {
                kind: config_ext::ServerLinkKind::Custom(protocol(
                    p,
                    config_ext::LinkComponent::literal("ok"),
                )?),
                link: "x".into(),
            },
        ],
    ] {
        let value = protocol(p, config_ext::ClientboundServerLinks::new(entries))?;
        stats.combine(pair(
            p,
            &value,
            ClientboundPacket::encode,
            config_ext::ClientboundServerLinks::decode_body,
            fixed,
        )?);
    }
    for invalid in [
        vec![1, 2],
        vec![1, 1, 10, 0],
        vec![1, 0, 0, 0],
        vec![1, 0, 8, 0, 2, 0xc0, 0x81, 0],
    ] {
        rejection(
            p,
            &invalid,
            &config_ext::ClientboundServerLinks::decode_body,
            &mut stats,
        )?;
    }
    matrix.add(p,partial,stats,"verified list/known/link URL/custom literal branches; bounded rich NBT wire, rich component semantic resolution still HOLD")?;
    let p = cb!(dialog::ConfigClearDialog, "minecraft:clear_dialog");
    matrix.add(
        p,
        typed,
        pair(
            p,
            &dialog::ConfigClearDialog,
            ClientboundPacket::encode,
            dialog::ConfigClearDialog::decode_body,
            fixed,
        )?,
        "empty unit",
    )?;
    let p = cb!(dialog::ConfigShowDialog, "minecraft:show_dialog");
    let dialog = dialog::Dialog {
        base: dialog::DialogBase {
            title: NbtTag::String("fixture".into()),
            external_title: None,
            can_close_with_escape: true,
            pause: false,
            after_action: dialog::AfterAction::Close,
            body: Vec::new(),
            inputs: Vec::new(),
        },
        kind: dialog::DialogKind::Notice {
            action: dialog::ActionButton {
                label: NbtTag::String("close".into()),
                tooltip: None,
                width: 100,
                action: None,
            },
        },
    };
    let show = protocol(p, dialog::ConfigShowDialog::new(&dialog))?;
    matrix.add(
        p,
        typed,
        pair(
            p,
            &show,
            ClientboundPacket::encode,
            dialog::ConfigShowDialog::decode_body,
            fixed,
        )?,
        "direct configuration NBT, not Play holder codec",
    )?;
    let p = cb!(
        config_ext::ClientboundCodeOfConduct,
        "minecraft:code_of_conduct"
    );
    matrix.add(
        p,
        typed,
        pair(
            p,
            &config_ext::ClientboundCodeOfConduct {
                code_of_conduct: "fixture".into(),
            },
            ClientboundPacket::encode,
            config_ext::ClientboundCodeOfConduct::decode_body,
            fixed,
        )?,
        "bounded UTF body",
    )?;
    matrix.finish()
}

// Strict completeness: the catalog count is not the count of complete typed
// bodies. No synthetic verified-codec adapter is installed to force a green gate.
pub fn run_phase_wire_roundtrip_matrix() -> Result<usize, String> {
    let report = phase_wire_matrix_report()?;
    let typed = report.count(WireCoverage::TypedBodyRoundtrip);
    if typed != report.cases.len()
        || report.dispatch_count(DispatchProbe::Unknown) != 0
        || report.dispatch_count(DispatchProbe::Rejected) != 0
        || report.dispatch_count(DispatchProbe::Mixed) != 0
    {
        return Err(format!(
            "pre-play HOLD: {} catalog rows, {typed} typed body roundtrips, {} directional, {} opaque, {} partial, {} binding-required, {} unified-decoder unknown",
            report.cases.len(),
            report.count(WireCoverage::DirectionalWitness),
            report.count(WireCoverage::OpaqueEnvelope),
            report.count(WireCoverage::PartialBranches),
            report.count(WireCoverage::BindingRequired),
            report.dispatch_count(DispatchProbe::Unknown),
        ));
    }
    Ok(typed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_report_exactly_matches_catalog_names_states_ids() {
        let source = include_str!("../../../docs/PROTOCOL_26_3_VERIFY_REPORT.json");
        let report: serde_json::Value = serde_json::from_str(source).unwrap();
        assert_eq!(report["run_id"], PHASE_REPORT_RUN_ID);
        assert_eq!(report["expected_protocol"], 777);
        assert_eq!(report["jar_sha256"], REPORT_RECORDED_JAR_SHA256);
        assert_eq!(report["reports_sha256"], REPORT_RECORDED_PACKETS_SHA256);
        let rows = report["rows"].as_array().unwrap();
        let report_preplay: BTreeSet<_> = rows
            .iter()
            .filter(|row| row["state"] != "play")
            .map(|row| {
                (
                    row["state"].as_str().unwrap(),
                    row["direction"].as_str().unwrap(),
                    row["id"].as_i64().unwrap(),
                    row["name"].as_str().unwrap(),
                )
            })
            .collect();
        let catalog: BTreeSet<_> = PHASE_PACKETS
            .iter()
            .map(|p| {
                (
                    p.state.as_report_key(),
                    p.direction,
                    i64::from(p.id),
                    p.name,
                )
            })
            .collect();
        assert_eq!(report_preplay.len(), 47);
        assert_eq!(report_preplay, catalog);
        assert_eq!(verify_all_phase_packet_ids(), Ok(47));
    }

    #[test]
    fn matrix_covers_all_rows_without_counting_missing_codecs_as_roundtrips() {
        let report = phase_wire_matrix_report().unwrap();
        assert_eq!(report.cases.len(), 47);
        assert_eq!(report.count(WireCoverage::TypedBodyRoundtrip), 34);
        assert_eq!(report.count(WireCoverage::DirectionalWitness), 10);
        assert_eq!(report.count(WireCoverage::OpaqueEnvelope), 0);
        assert_eq!(report.count(WireCoverage::PartialBranches), 3);
        assert_eq!(report.count(WireCoverage::BindingRequired), 0);
        for case in &report.cases {
            if case.coverage == WireCoverage::BindingRequired {
                assert_eq!(case.checks.body_samples, 0);
            } else {
                assert!(case.checks.body_samples > 0);
                assert!(case.checks.frame_roundtrips >= case.checks.body_samples * 3);
                assert_eq!(
                    case.checks.frame_roundtrips,
                    case.checks.incomplete_frame_holds
                );
            }
        }
        assert_eq!(report.malformed_frame_rejections, 1);
        let samples = report
            .cases
            .iter()
            .map(|r| r.checks.body_samples)
            .sum::<usize>();
        let frames = report
            .cases
            .iter()
            .map(|r| r.checks.frame_roundtrips)
            .sum::<usize>();
        let rejects = report
            .cases
            .iter()
            .map(|r| r.checks.decoder_rejections)
            .sum::<usize>();
        let boundary = report
            .cases
            .iter()
            .map(|r| r.checks.boundary_rejections)
            .sum::<usize>();
        println!(
            "phase audit: {samples} body samples, {frames} framed samples, {rejects} decoder and {boundary} exact-boundary rejections, origin={:?}",
            report.compiled_id_origin
        );
    }

    #[test]
    fn strict_phase_matrix_reports_directional_and_dispatch_coverage() {
        let reason = run_phase_wire_roundtrip_matrix().unwrap_err();
        assert!(reason.contains("47 catalog rows"));
        assert!(reason.contains("34 typed body roundtrips"));
        assert!(reason.contains("0 binding-required"));
        assert!(reason.contains("10 directional"));
        assert!(reason.contains("6 unified-decoder unknown"));
    }

    #[test]
    fn local_unified_decoder_reports_missing_routes() {
        let report = phase_wire_matrix_report().unwrap();
        assert_eq!(report.dispatch_count(DispatchProbe::Typed), 12);
        assert_eq!(report.dispatch_count(DispatchProbe::Unknown), 6);
        assert_eq!(report.dispatch_count(DispatchProbe::NotApplicable), 29);
        let unknown: BTreeSet<_> = report
            .cases
            .iter()
            .filter(|r| r.checks.dispatch == DispatchProbe::Unknown)
            .map(|r| (r.packet.state.as_report_key(), r.packet.name))
            .collect();
        assert_eq!(
            unknown,
            BTreeSet::from([
                ("login", "minecraft:custom_query_answer"),
                ("login", "minecraft:cookie_response"),
                ("configuration", "minecraft:cookie_response"),
                ("configuration", "minecraft:custom_payload"),
                ("configuration", "minecraft:pong"),
                ("configuration", "minecraft:accept_code_of_conduct"),
            ])
        );
    }

    #[test]
    fn unit_body_valid_empty_and_separate_boundary_rejection() {
        let p = sb!(status::StatusRequest, "minecraft:status_request");
        assert!(exact(p, &[], status::StatusRequest::decode).is_ok());
        assert!(status::StatusRequest::decode(&mut PacketReader::new(&[1])).is_ok());
        assert!(matches!(
            exact(p, &[1], status::StatusRequest::decode),
            Err(ProtocolError::TrailingBytes { .. })
        ));
        let report = phase_wire_matrix_report().unwrap();
        let row = report.cases.iter().find(|r| r.packet == p).unwrap();
        assert_eq!(row.checks.decoder_rejections, 0);
        assert_eq!(row.checks.boundary_rejections, 1);
    }

    #[test]
    fn nested_click_trailing_byte_is_rejected() {
        let report = phase_wire_matrix_report().unwrap();
        let row = report
            .cases
            .iter()
            .find(|r| r.packet == sb!(config::CustomClickAction, "minecraft:custom_click_action"))
            .unwrap();
        assert_eq!(row.coverage, WireCoverage::TypedBodyRoundtrip);
        assert_eq!(row.checks.body_samples, 2);
        assert!(row.note.contains("rejected nested trailing byte"));
    }

    #[test]
    fn opaque_tail_is_not_rejected_as_a_truncated_required_field() {
        let value = login_ext::CustomQueryAnswer::new(300, Some(vec![7, 8])).unwrap();
        let mut body = BytesMut::new();
        value.encode_body(&mut body).unwrap();
        assert_eq!(
            login_ext::CustomQueryAnswer::decode(&mut PacketReader::new(&body))
                .unwrap()
                .payload(),
            Some(&[7, 8][..])
        );
        // A canonical present marker with empty terminal body is valid;
        // an absent marker or an incomplete transaction VarInt is not.
        assert_eq!(
            login_ext::CustomQueryAnswer::decode(&mut PacketReader::new(&body[..3]))
                .unwrap()
                .payload(),
            Some(&[][..])
        );
        assert!(login_ext::CustomQueryAnswer::decode(&mut PacketReader::new(&body[..2])).is_err());
        assert!(login_ext::CustomQueryAnswer::decode(&mut PacketReader::new(&body[..1])).is_err());
    }
}
