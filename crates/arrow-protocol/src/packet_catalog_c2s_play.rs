#![forbid(unsafe_code)]
//! Independent Play/C2S typed decoder catalog and executable coverage matrix.
//!
//! Resource order follows docs/PROTOCOL_26_3_VERIFY_REPORT.json, run
//! 1e4dccfedab5161982c23c07 (26.3, protocol 777; static gate HOLD).
//! Report SHA256 B5F5D616FB344043107ED4ADF243B046A9250D467083587F167C9BD799D2F008.
//! Every descriptor ID and state is obtained from its actual ServerboundPacket
//! implementation. The build-generated table is checked separately.
//! Fixtures exercise current Rust wire parsers, not Java/client acceptance.
//! This module has no network I/O, handler dispatch, permissions or auth effects.

use std::collections::BTreeSet;

use crate::generated::{self, packet_ids};
use crate::packets::{
    ServerboundPacket, chat_commands, inventory, play, play_c2s_blocks_books,
    play_c2s_inventory_recipe, play_c2s_session_chat, play_c2s_world_vehicles, vanilla_play,
};
use crate::{PacketDirection, PacketReader, ProtocolError, ProtocolResult, ProtocolState};

const COUNT: usize = 69;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlayC2SDescriptor {
    pub id: i32,
    pub name: &'static str,
    pub type_name: &'static str,
}
#[derive(Clone, Copy)]
struct Binding {
    descriptor: PlayC2SDescriptor,
    state: ProtocolState,
    decode: fn(&[u8]) -> ProtocolResult<()>,
    fixture: fn() -> Fixture,
}

fn decode_exact<T: ServerboundPacket>(payload: &[u8]) -> ProtocolResult<()> {
    let mut reader = PacketReader::new(payload);
    let value = T::decode(&mut reader)?;
    // Retain the actual decoder's error; additionally require outer exhaustion.
    drop(value);
    if !reader.is_empty() {
        return Err(ProtocolError::TrailingBytes {
            packet_id: T::PACKET_ID,
            remaining: reader.remaining(),
        });
    }
    Ok(())
}

macro_rules! define_catalog {
    ($($name:literal => $ty:path, $fixture:expr;)*) => {
        pub const PLAY_C2S_PACKETS: [PlayC2SDescriptor; COUNT] = [
            $(PlayC2SDescriptor {
                id: <$ty as ServerboundPacket>::PACKET_ID,
                name: $name,
                type_name: stringify!($ty),
            },)*
        ];
        const BINDINGS: [Binding; COUNT] = [
            $(Binding {
                descriptor: PlayC2SDescriptor {
                    id: <$ty as ServerboundPacket>::PACKET_ID,
                    name: $name, type_name: stringify!($ty),
                },
                state: <$ty as ServerboundPacket>::STATE,
                decode: decode_exact::<$ty>,
                fixture: || $fixture,
            },)*
        ];
    };
}

// CommandSuggestion is the typed path explicitly referenced in server.rs.
// The separate packet_wire_c2s_play.rs uses CommandSuggestionC2S with the same
// ID. This audit selects one real parser, records the duplicate as unresolved,
// and exercises both; it does not silently invent a single native route.
define_catalog! {
    "minecraft:accept_teleportation" => play::AcceptTeleportation, closed(teleport_fixture());
    "minecraft:attack" => inventory::Attack, closed(vec![1]);
    "minecraft:block_entity_tag_query" => play_c2s_blocks_books::BlockEntityTagQueryC2S, closed([vec![1], vec![0; 8]].concat());
    "minecraft:bundle_item_selected" => play_c2s_inventory_recipe::BundleItemSelectedC2S, closed(vec![1, 0]);
    "minecraft:change_difficulty" => play_c2s_world_vehicles::ServerboundChangeDifficulty, difficulty_fixture();
    "minecraft:change_game_mode" => vanilla_play::ChangeGameModeC2S, closed(vec![1]);
    "minecraft:chat_ack" => play_c2s_session_chat::ChatAckC2S, closed(vec![1]);
    "minecraft:chat_command" => play::ChatCommand, closed(utf("help"));
    "minecraft:chat_command_signed" => play_c2s_session_chat::ChatCommandSignedC2S, closed(signed_command_fixture());
    "minecraft:chat" => chat_commands::ChatMessage, closed(chat_fixture());
    "minecraft:chat_session_update" => play_c2s_session_chat::ChatSessionUpdateC2S, closed(chat_session_fixture());
    "minecraft:chunk_batch_received" => play::ChunkBatchReceived, closed(4.0_f32.to_be_bytes().to_vec());
    "minecraft:client_command" => vanilla_play::ClientCommandC2S, closed(vec![1]);
    "minecraft:client_tick_end" => play_c2s_session_chat::ClientTickEndC2S, closed(Vec::new());
    "minecraft:client_information" => play::PlayClientInformation, limited(client_information_fixture(), "particle_status may be absent in current decoder");
    "minecraft:command_suggestion" => chat_commands::CommandSuggestion, limited(suggestion_fixture(), "duplicate typed CommandSuggestion route exists");
    "minecraft:configuration_acknowledged" => play_c2s_session_chat::ConfigurationAcknowledgedC2S, closed(Vec::new());
    "minecraft:container_button_click" => play_c2s_inventory_recipe::ContainerButtonClickC2S, closed(vec![1, 2]);
    "minecraft:container_click" => inventory::ContainerClickC2S, closed(container_click_fixture());
    "minecraft:container_close" => inventory::ContainerCloseC2S, closed(vec![1]);
    "minecraft:container_slot_state_changed" => play_c2s_inventory_recipe::ContainerSlotStateChangedC2S, closed(vec![2, 1, 1]);
    "minecraft:cookie_response" => play_c2s_session_chat::CookieResponseC2S, closed(cookie_fixture());
    "minecraft:custom_payload" => play_c2s_session_chat::CustomPayloadC2S, custom_payload_case();
    "minecraft:debug_subscription_request" => play_c2s_world_vehicles::ServerboundDebugSubscriptionRequest, debug_subscription_fixture();
    "minecraft:edit_book" => play_c2s_blocks_books::EditBookC2S, closed(edit_book_fixture());
    "minecraft:entity_tag_query" => play_c2s_blocks_books::EntityTagQueryC2S, closed(vec![1, 2]);
    "minecraft:interact" => inventory::Interact, closed(vec![1, 0, 0, 0]);
    "minecraft:jigsaw_generate" => play_c2s_blocks_books::JigsawGenerateC2S, closed([vec![0; 8], vec![1, 0]].concat());
    "minecraft:keep_alive" => play::PlayKeepAliveC2S, closed(42_i64.to_be_bytes().to_vec());
    "minecraft:lock_difficulty" => play_c2s_world_vehicles::ServerboundLockDifficulty, closed(vec![1]);
    "minecraft:move_player_pos" => play::MovePlayerPos, closed([position_fixture(), vec![1]].concat());
    "minecraft:move_player_pos_rot" => play::MovePlayerPosRot, closed([position_fixture(), rotation_fixture(), vec![1]].concat());
    "minecraft:move_player_rot" => play::MovePlayerRot, closed([rotation_fixture(), vec![1]].concat());
    "minecraft:move_player_status_only" => play::MovePlayerStatusOnly, closed(vec![1]);
    "minecraft:move_vehicle" => play_c2s_world_vehicles::ServerboundMoveVehicle, vehicle_fixture();
    "minecraft:paddle_boat" => play_c2s_world_vehicles::ServerboundPaddleBoat, closed(vec![1, 0]);
    "minecraft:pick_item_from_block" => play_c2s_world_vehicles::ServerboundPickItemFromBlock, closed([vec![0; 8], vec![0]].concat());
    "minecraft:pick_item_from_entity" => play_c2s_world_vehicles::ServerboundPickItemFromEntity, closed(vec![1, 0]);
    "minecraft:ping_request" => play_c2s_session_chat::PingRequestC2S, closed(42_i64.to_be_bytes().to_vec());
    "minecraft:place_recipe" => play_c2s_inventory_recipe::PlaceRecipeC2S, closed(vec![1, 2, 0]);
    "minecraft:player_abilities" => vanilla_play::PlayerAbilitiesC2S, closed(vec![2]);
    "minecraft:player_action" => play::PlayerAction, closed([vec![0], vec![0; 8], vec![1, 1]].concat());
    "minecraft:player_command" => vanilla_play::PlayerCommandC2S, closed(vec![1, 0, 0]);
    "minecraft:player_input" => play::PlayerInput, closed(vec![1]);
    "minecraft:player_loaded" => play::PlayerLoaded, closed(Vec::new());
    "minecraft:pong" => play_c2s_session_chat::PongC2S, closed(42_i32.to_be_bytes().to_vec());
    "minecraft:punch" => vanilla_play::SwingC2S, closed(Vec::new());
    "minecraft:recipe_book_change_settings" => play_c2s_inventory_recipe::RecipeBookChangeSettingsC2S, closed(vec![0, 1, 0]);
    "minecraft:recipe_book_seen_recipe" => play_c2s_inventory_recipe::RecipeBookSeenRecipeC2S, closed(vec![1]);
    "minecraft:rename_item" => play_c2s_inventory_recipe::RenameItemC2S, closed(utf("fixture"));
    "minecraft:resource_pack" => play::PlayResourcePackResponse, closed([vec![0; 16], vec![0]].concat());
    "minecraft:seen_advancements" => play_c2s_world_vehicles::ServerboundSeenAdvancements, seen_fixture();
    "minecraft:select_trade" => play_c2s_inventory_recipe::SelectTradeC2S, closed(vec![1]);
    "minecraft:set_beacon" => play_c2s_inventory_recipe::SetBeaconC2S, closed(vec![0, 0]);
    "minecraft:set_carried_item" => inventory::SetCarriedItemC2S, closed(vec![0, 1]);
    "minecraft:set_command_block" => play_c2s_blocks_books::SetCommandBlockC2S, closed(command_block_fixture());
    "minecraft:set_command_minecart" => play_c2s_blocks_books::SetCommandMinecartC2S, closed([vec![1], utf("help"), vec![1]].concat());
    "minecraft:set_creative_mode_slot" => vanilla_play::SetCreativeModeSlotC2S, closed(vec![0, 9, 0]);
    "minecraft:set_game_rule" => play_c2s_world_vehicles::ServerboundSetGameRule, set_game_rule_fixture();
    "minecraft:set_jigsaw_block" => play_c2s_blocks_books::SetJigsawBlockC2S, closed(jigsaw_fixture());
    "minecraft:set_structure_block" => play_c2s_blocks_books::SetStructureBlockC2S, closed(structure_fixture());
    "minecraft:set_test_block" => play_c2s_world_vehicles::ServerboundSetTestBlock, test_block_fixture();
    "minecraft:sign_update" => play_c2s_blocks_books::SignUpdateC2S, closed(sign_fixture());
    "minecraft:spectator_action" => play_c2s_world_vehicles::ServerboundSpectatorAction, closed(vec![0]);
    "minecraft:teleport_to_entity" => play_c2s_world_vehicles::ServerboundTeleportToEntity, closed(vec![0; 16]);
    "minecraft:test_instance_block_action" => play_c2s_world_vehicles::ServerboundTestInstanceBlockAction, test_instance_fixture();
    "minecraft:use_item_on" => play::UseItemOn, closed(use_item_on_fixture());
    "minecraft:use_item" => inventory::UseItem, closed([vec![0, 1], rotation_fixture()].concat());
    "minecraft:custom_click_action" => play::PlayCustomClickAction, nested_click_fixture();
}

pub fn verify_all_play_c2s_ids() -> Result<usize, String> {
    let official = packet_ids::play::serverbound::ALL;
    if official.len() != COUNT {
        return Err(format!(
            "generated play/serverbound table has {} rows, expected {COUNT}",
            official.len()
        ));
    }
    let mut ids = BTreeSet::new();
    let mut names = BTreeSet::new();
    for (index, (descriptor, binding)) in PLAY_C2S_PACKETS.iter().zip(&BINDINGS).enumerate() {
        if descriptor != &binding.descriptor || binding.state != ProtocolState::Play {
            return Err(format!(
                "trait phase/binding mismatch for {}",
                descriptor.name
            ));
        }
        if descriptor.id != index as i32
            || !ids.insert(descriptor.id)
            || !names.insert(descriptor.name)
        {
            return Err(format!(
                "non-bijective Play C2S id/name at {}: {}",
                index, descriptor.name
            ));
        }
        if generated::packet_id(
            ProtocolState::Play,
            PacketDirection::Serverbound,
            descriptor.name,
        ) != Some(descriptor.id)
            || generated::packet_name(
                ProtocolState::Play,
                PacketDirection::Serverbound,
                descriptor.id,
            ) != Some(descriptor.name)
        {
            return Err(format!("generated table mismatch for {}", descriptor.name));
        }
    }
    for &(name, id) in official {
        if !PLAY_C2S_PACKETS
            .iter()
            .any(|descriptor| descriptor.id == id && descriptor.name == name)
        {
            return Err(format!(
                "extra or contradictory generated Play C2S row {name} ({id})"
            ));
        }
    }
    Ok(ids.len())
}

pub fn dispatch_decode_play_c2s(packet_id: i32, payload: &[u8]) -> ProtocolResult<&'static str> {
    let mut matches = BINDINGS.iter().filter(|b| b.descriptor.id == packet_id);
    let binding = matches.next().ok_or(ProtocolError::InvalidDiscriminant {
        kind: "Play C2S packet id",
        value: packet_id,
    })?;
    if matches.next().is_some() {
        return Err(ProtocolError::InvalidDiscriminant {
            kind: "duplicate Play C2S packet id",
            value: packet_id,
        });
    }
    if binding.state != ProtocolState::Play {
        return Err(ProtocolError::WrongState {
            state: binding.state,
        });
    }
    (binding.decode)(payload)?;
    Ok(binding.descriptor.name)
}

// The strict matrix must not conflate a present descriptor, a known decoder
// rejection due to missing binding, and a genuine successful wire parse.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MatrixIssue {
    pub id: i32,
    pub name: &'static str,
    pub detail: String,
}
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PlayC2SMatrixReport {
    pub catalog_rows: usize,
    pub attempted_packets: usize,
    pub positive_packets: usize,
    pub rejected_prefixes: usize,
    pub rejected_malformed: usize,
    pub rejected_unbound_context: usize,
    pub rejected_blocked_probes: usize,
    pub blocked_packets: Vec<MatrixIssue>,
    pub partial_packets: Vec<MatrixIssue>,
    pub failures: Vec<MatrixIssue>,
    pub generated_packets_report_loaded: bool,
}
impl PlayC2SMatrixReport {
    pub fn is_complete(&self) -> bool {
        self.catalog_rows == COUNT
            && self.attempted_packets == COUNT
            && self.positive_packets == COUNT
            && self.blocked_packets.is_empty()
            && self.partial_packets.is_empty()
            && self.failures.is_empty()
    }
}
struct InvalidProbe {
    bytes: Vec<u8>,
    label: &'static str,
    context_missing: bool,
}
enum Fixture {
    Positive {
        payload: Vec<u8>,
        // Open custom-payload tails can be shortened without truncating the
        // mandatory identifier, and can accept additional opaque payload bytes.
        required_prefix: usize,
        malformed: Vec<InvalidProbe>,
        limitation: Option<&'static str>,
    },
}

fn closed(payload: Vec<u8>) -> Fixture {
    let mut trailing = payload.clone();
    trailing.push(0xa5);
    Fixture::Positive {
        required_prefix: payload.len(),
        payload,
        malformed: vec![InvalidProbe {
            bytes: trailing,
            label: "outer trailing byte",
            context_missing: false,
        }],
        limitation: None,
    }
}
fn limited(payload: Vec<u8>, limitation: &'static str) -> Fixture {
    match closed(payload) {
        Fixture::Positive {
            payload,
            required_prefix,
            malformed,
            ..
        } => Fixture::Positive {
            payload,
            required_prefix,
            malformed,
            limitation: Some(limitation),
        },
    }
}

fn custom_payload_case() -> Fixture {
    let header = utf("minecraft:brand");
    let payload = [header.clone(), utf("vanilla")].concat();
    let oversized = [header.clone(), vec![0u8; 32_768]].concat();
    Fixture::Positive {
        required_prefix: header.len(),
        payload,
        malformed: vec![
            InvalidProbe {
                bytes: vec![1, 0xff],
                label: "invalid channel UTF-8",
                context_missing: false,
            },
            InvalidProbe {
                bytes: utf("INVALID:CHANNEL"),
                label: "non-canonical uppercase channel",
                context_missing: false,
            },
            InvalidProbe {
                bytes: oversized,
                label: "payload exceeds 32767-byte cap",
                context_missing: false,
            },
        ],
        limitation: None,
    }
}
fn debug_subscription_fixture() -> Fixture {
    let base = closed(vec![2, 0, 14]);
    let base = add_invalid(
        base,
        vec![1, 16],
        "debug subscription ID out of 26.3 range (0..=15)",
    );
    let base = add_invalid(base, vec![2, 1, 1], "duplicate debug subscription ID");
    add_invalid(
        base,
        vec![1, 0xff, 0xff, 0xff, 0xff, 0x0f],
        "negative debug subscription ID",
    )
}
fn set_game_rule_fixture() -> Fixture {
    let payload = [vec![1], utf("minecraft:keep_inventory"), utf("true")].concat();
    let unknown = [vec![1], utf("minecraft:unknown_rule"), utf("true")].concat();
    let bad_utf8 = vec![1, 1, 0xff, 0];
    let base = add_invalid(closed(payload), unknown, "unknown MC 26.3 game rule key");
    add_invalid(base, bad_utf8, "invalid game rule UTF-8")
}
fn issue(descriptor: PlayC2SDescriptor, detail: impl Into<String>) -> MatrixIssue {
    MatrixIssue {
        id: descriptor.id,
        name: descriptor.name,
        detail: detail.into(),
    }
}
pub fn inspect_play_c2s_decode_matrix() -> Result<PlayC2SMatrixReport, String> {
    let mut result = PlayC2SMatrixReport {
        catalog_rows: verify_all_play_c2s_ids()?,
        generated_packets_report_loaded: generated::REPORTS_PACKETS_LOADED,
        ..PlayC2SMatrixReport::default()
    };
    for binding in BINDINGS {
        let d = binding.descriptor;
        result.attempted_packets += 1;
        match (binding.fixture)() {
            Fixture::Positive {
                payload,
                required_prefix,
                malformed,
                limitation,
            } => {
                match dispatch_decode_play_c2s(d.id, &payload) {
                    Ok(name) if name == d.name => {
                        result.positive_packets += 1;
                    }
                    Ok(name) => result
                        .failures
                        .push(issue(d, format!("returned wrong packet name {name}"))),
                    Err(err) => result
                        .failures
                        .push(issue(d, format!("positive wire witness rejected: {err}"))),
                }
                if let Some(note) = limitation {
                    result.partial_packets.push(issue(d, note));
                }
                if required_prefix > payload.len() {
                    return Err(format!("invalid mandatory-prefix fixture for {}", d.name));
                }
                // Every proper prefix of the mandatory region must reject.
                // For legitimate variable/open tails, do not mistake legal
                // shorter payloads for malformed framing.
                for cut in 0..required_prefix {
                    match dispatch_decode_play_c2s(d.id, &payload[..cut]) {
                        Err(_) => result.rejected_prefixes += 1,
                        Ok(_) => result.failures.push(issue(
                            d,
                            format!("mandatory prefix {cut}/{} accepted", payload.len()),
                        )),
                    }
                }
                for probe in malformed {
                    match dispatch_decode_play_c2s(d.id, &probe.bytes) {
                        Err(_) if probe.context_missing => result.rejected_unbound_context += 1,
                        Err(_) => result.rejected_malformed += 1,
                        Ok(_) => result.failures.push(issue(
                            d,
                            format!("malformed probe accepted: {}", probe.label),
                        )),
                    }
                }
            }
        }
    }
    Ok(result)
}
pub fn run_play_c2s_decode_matrix() -> Result<usize, String> {
    let result = inspect_play_c2s_decode_matrix()?;
    if !result.is_complete() {
        let issues = result
            .blocked_packets
            .iter()
            .chain(&result.partial_packets)
            .chain(&result.failures)
            .map(|i| format!("{} {}: {}", i.id, i.name, i.detail))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(format!(
            "HOLD: {} attempted; {} positive; {} blocked; {} partial; {} failures. {issues}",
            result.attempted_packets,
            result.positive_packets,
            result.blocked_packets.len(),
            result.partial_packets.len(),
            result.failures.len()
        ));
    }
    Ok(result.positive_packets)
}

// Wire witnesses are written independently of the packet encode methods. No
// private keys, credentials, or authenticated user commands are used. Synthetic
// chat/key bytes exercise length/framing only, not cryptographic validity.
fn utf(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    // All inputs are small static fixture strings.
    let (bytes, len) = crate::types::encode_varint_stack(s.len() as i32);
    out.extend_from_slice(&bytes[..len]);
    out.extend_from_slice(s.as_bytes());
    out
}
// Independent protocol-777 payload witnesses derived from the local named
// Java server class STREAM_CODEC/constructors. No Rust encoder is used.
fn add_invalid(mut fixture: Fixture, bytes: Vec<u8>, label: &'static str) -> Fixture {
    let Fixture::Positive { malformed, .. } = &mut fixture;
    malformed.push(InvalidProbe {
        bytes,
        label,
        context_missing: false,
    });
    fixture
}
fn difficulty_fixture() -> Fixture {
    add_invalid(closed(vec![3]), vec![4], "Difficulty id out of range")
}
fn vehicle_fixture() -> Fixture {
    let payload = [position_fixture(), rotation_fixture(), vec![1]].concat();
    let mut nan = payload.clone();
    nan[..8].copy_from_slice(&f64::NAN.to_be_bytes());
    let mut invalid = payload.clone();
    invalid[32] = 2;
    add_invalid(
        add_invalid(closed(payload), nan, "nonfinite vehicle pose"),
        invalid,
        "invalid onGround bool",
    )
}
fn seen_fixture() -> Fixture {
    add_invalid(
        closed([vec![0], b"\x14minecraft:story/root".to_vec()].concat()),
        vec![2],
        "SeenAdvancements action out of range",
    )
}
fn test_block_fixture() -> Fixture {
    let pos = [0x00, 0x00, 0x03, 0x3f, 0xff, 0xff, 0x80, 0x46];
    let payload = [pos.as_slice(), &[2, 11], b"assert_fail"].concat();
    let bad = [pos.as_slice(), &[4, 0]].concat();
    let utf = [pos.as_slice(), &[2, 1, 0xff]].concat();
    add_invalid(
        add_invalid(closed(payload), bad, "TestBlockMode id out of range"),
        utf,
        "invalid TestBlock UTF-8",
    )
}
fn test_instance_fixture() -> Fixture {
    // (-4,65,9), RUN, optional key, Vec3i=5,4,5, rotation90,
    // ignoreEntities, RUNNING, optional anonymous NBT string "ok".
    let payload = [
        vec![0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x90, 0x41, 6, 1, 21],
        b"minecraft:always_pass".to_vec(),
        vec![5, 4, 5, 1, 1, 1, 1, 8, 0, 2, b'o', b'k'],
    ]
    .concat();
    let mut bad_action = payload.clone();
    bad_action[8] = 7;
    let mut bad_optional = payload.clone();
    bad_optional[9] = 2;
    let mut bad_rotation = payload.clone();
    bad_rotation[35] = 4;
    // Components have exact wire framing and literal witness; nested
    // registry-aware rich-component semantic interpretation remains open.
    let fixture = limited(
        payload,
        "TestInstance rich component registry semantics remain native; bounded NBT wire verified",
    );
    add_invalid(
        add_invalid(
            add_invalid(fixture, bad_action, "TestInstance Action out of range"),
            bad_optional,
            "invalid test key optional bool",
        ),
        bad_rotation,
        "Rotation id out of range",
    )
}
fn position_fixture() -> Vec<u8> {
    let mut out = Vec::new();
    for coordinate in [1.0_f64, 2.0, -3.0] {
        out.extend_from_slice(&coordinate.to_be_bytes());
    }
    out
}
fn rotation_fixture() -> Vec<u8> {
    [45.0_f32.to_be_bytes(), (-10.0_f32).to_be_bytes()].concat()
}
fn teleport_fixture() -> Vec<u8> {
    [vec![1], position_fixture(), rotation_fixture()].concat()
}
fn signed_command_fixture() -> Vec<u8> {
    // command, timestamp, salt, empty signatures, offset, fixed 20-bit ACK, checksum
    [utf("help"), vec![0; 16], vec![0, 0, 0, 0, 0, 0]].concat()
}
fn chat_fixture() -> Vec<u8> {
    // message, timestamp, salt, absent signature, count, ACK, checksum
    [utf("fixture"), vec![0; 16], vec![0, 0, 0, 0, 0, 0]].concat()
}
fn chat_session_fixture() -> Vec<u8> {
    // UUID + i64, then two one-byte opaque synthetic arrays.
    [vec![0; 24], vec![1, 0x30, 1, 0]].concat()
}
fn client_information_fixture() -> Vec<u8> {
    [utf("en_us"), vec![8, 0, 1, 0x7f, 1, 0, 1, 0]].concat()
}
fn suggestion_fixture() -> Vec<u8> {
    [vec![1], utf("help")].concat()
}
fn container_click_fixture() -> Vec<u8> {
    // ID/state VarInts, slot i16, button, click type, changed-count, empty carried hash.
    vec![0, 1, 0, 9, 0, 0, 0, 0]
}
fn cookie_fixture() -> Vec<u8> {
    [utf("fixture:cookie"), vec![1, 2, 0x10, 0x20]].concat()
}
fn edit_book_fixture() -> Vec<u8> {
    [vec![0, 1], utf("page"), vec![1], utf("title")].concat()
}
fn command_block_fixture() -> Vec<u8> {
    [vec![0; 8], utf("help"), vec![0, 1]].concat()
}
fn jigsaw_fixture() -> Vec<u8> {
    [
        vec![0; 8],
        utf("minecraft:empty"),
        utf("minecraft:empty"),
        utf("minecraft:empty"),
        utf("minecraft:air"),
        utf("rollable"),
        vec![0, 0],
    ]
    .concat()
}
fn structure_fixture() -> Vec<u8> {
    // pos, update/mode, name, signed offset, size, mirror/rotation, metadata,
    // finite integrity, seed VarLong, flags.
    [
        vec![0; 8],
        vec![0, 0],
        utf("fixture"),
        vec![0, 0, 0, 1, 1, 1, 0, 0],
        utf(""),
        1.0_f32.to_be_bytes().to_vec(),
        vec![0, 0],
    ]
    .concat()
}
fn sign_fixture() -> Vec<u8> {
    [vec![0; 8], utf("a"), utf(""), utf(""), utf(""), vec![1]].concat()
}
fn use_item_on_fixture() -> Vec<u8> {
    [
        vec![0],
        vec![0; 8],
        vec![1],
        0.5_f32.to_be_bytes().to_vec(),
        0.5_f32.to_be_bytes().to_vec(),
        0.5_f32.to_be_bytes().to_vec(),
        vec![0, 0, 1],
    ]
    .concat()
}
fn nested_click_fixture() -> Fixture {
    let payload = [utf("fixture:action"), vec![1, 0]].concat();
    let trailing = [payload.clone(), vec![0xa5]].concat();
    // Optional NBT TAG_End plus an extra byte INSIDE the prefixed sub-body.
    // This is a distinct malformed witness even when the outer reader ends.
    Fixture::Positive {
        required_prefix: payload.len(),
        payload,
        malformed: vec![
            InvalidProbe {
                bytes: trailing,
                label: "outer trailing byte",
                context_missing: false,
            },
            InvalidProbe {
                bytes: [utf("fixture:action"), vec![2, 0, 0x7f]].concat(),
                label: "nested NBT trailing byte",
                context_missing: false,
            },
        ],
        limitation: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn all_ids_match_traits_and_pinned_report() {
        assert_eq!(verify_all_play_c2s_ids().unwrap(), COUNT);
        // An independent pinned report, not merely the self-generated table.
        let pinned: Value = serde_json::from_str(include_str!(
            "../../../docs/PROTOCOL_26_3_VERIFY_REPORT.json"
        ))
        .unwrap();
        assert_eq!(pinned["expected_version"], "26.3");
        assert_eq!(pinned["expected_protocol"], 777);
        assert_eq!(pinned["run_id"], "1e4dccfedab5161982c23c07");
        let rows = pinned["rows"].as_array().unwrap();
        let play_rows: Vec<_> = rows
            .iter()
            .filter(|r| r["state"] == "play" && r["direction"] == "serverbound")
            .collect();
        assert_eq!(play_rows.len(), COUNT);
        for descriptor in PLAY_C2S_PACKETS {
            let exact: Vec<_> = play_rows
                .iter()
                .filter(|row| row["id"].as_i64() == Some(i64::from(descriptor.id)))
                .collect();
            assert_eq!(exact.len(), 1);
            assert_eq!(exact[0]["name"].as_str(), Some(descriptor.name));
            let name = descriptor.type_name.rsplit("::").next().unwrap().trim();
            assert!(
                exact[0]["rust"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|candidate| candidate["type"] == name
                        && candidate["trait"] == "ServerboundPacket")
            );
        }
    }

    #[test]
    fn matrix_attempts_every_real_binding_without_false_pass() {
        let report = inspect_play_c2s_decode_matrix().unwrap();
        assert_eq!(report.catalog_rows, COUNT);
        assert_eq!(report.attempted_packets, COUNT);
        assert_eq!(report.positive_packets, COUNT, "{report:#?}");
        assert!(report.blocked_packets.is_empty(), "{report:#?}");
        for id in [4, 34, 51, 61, 65] {
            assert!(!report.failures.iter().any(|i| i.id == id), "{report:#?}");
        }
        assert!(
            report
                .partial_packets
                .iter()
                .any(|i| i.id == 65 && i.detail.contains("registry semantics"))
        );
        assert!(report.rejected_prefixes > 0 && report.rejected_malformed > 0);
        assert_eq!(report.rejected_unbound_context, 0);
        assert_eq!(report.rejected_blocked_probes, 0);
        assert_eq!(report.failures.len(), 1, "{report:#?}");
        println!(
            "matrix: rows={} attempted={} positive={} blocked={} partial={} failures={} prefix_reject={} malformed_reject={} context_reject={} blocked_probe_reject={} official_packet_report_loaded={}",
            report.catalog_rows,
            report.attempted_packets,
            report.positive_packets,
            report.blocked_packets.len(),
            report.partial_packets.len(),
            report.failures.len(),
            report.rejected_prefixes,
            report.rejected_malformed,
            report.rejected_unbound_context,
            report.rejected_blocked_probes,
            report.generated_packets_report_loaded
        );
        for gap in report
            .blocked_packets
            .iter()
            .chain(&report.partial_packets)
            .chain(&report.failures)
        {
            println!("{} {}: {}", gap.id, gap.name, gap.detail);
        }
        assert!(!report.is_complete());
    }

    #[test]
    fn strict_play_c2s_matrix_reports_remaining_registry_notes() {
        let error = run_play_c2s_decode_matrix().unwrap_err();
        assert!(
            error.contains("69 attempted; 69 positive; 0 blocked"),
            "{error}"
        );
        assert!(error.contains("rich component registry semantics"));
    }

    #[test]
    fn five_resolved_packets_accept_independent_alternate_witnesses() {
        for (id, wire) in [
            (4, vec![0]),
            (4, vec![1]),
            (4, vec![2]),
            (4, vec![3]),
            (51, vec![1]),
            (51, b"\x00\x14minecraft:story/root".to_vec()),
            (61, [vec![0; 8], vec![3, 0]].concat()),
            (65, [vec![0; 8], vec![0, 0, 1, 2, 3, 0, 0, 0, 0]].concat()),
            (
                65,
                [vec![0; 8], vec![6, 0, 1, 2, 3, 3, 1, 2, 1, 8, 0, 1, b'x']].concat(),
            ),
        ] {
            assert!(
                dispatch_decode_play_c2s(id, &wire).is_ok(),
                "valid alternate id {id}"
            );
            for cut in 0..wire.len() {
                assert!(
                    dispatch_decode_play_c2s(id, &wire[..cut]).is_err(),
                    "id {id} prefix {cut}"
                );
            }
            let mut trailing = wire;
            trailing.push(0xa5);
            assert!(dispatch_decode_play_c2s(id, &trailing).is_err());
        }
    }

    #[test]
    fn unknown_and_out_of_phase_ids_fail() {
        for id in [-1, COUNT as i32, i32::MAX] {
            assert!(
                matches!(dispatch_decode_play_c2s(id,&[]),Err(ProtocolError::InvalidDiscriminant { value,.. }) if value==id)
            );
        }
        assert!(BINDINGS.iter().all(|b| b.state == ProtocolState::Play));
    }

    #[test]
    fn preserve_exact_decoder_error_and_outer_exhaustion() {
        let bad = [0x80];
        let direct = <inventory::Attack as ServerboundPacket>::decode(&mut PacketReader::new(&bad))
            .unwrap_err();
        let through = dispatch_decode_play_c2s(inventory::Attack::PACKET_ID, &bad).unwrap_err();
        assert_eq!(format!("{direct:?}"), format!("{through:?}"));
        assert!(matches!(
            dispatch_decode_play_c2s(play::PlayerLoaded::PACKET_ID, &[0]),
            Err(ProtocolError::TrailingBytes { remaining: 1, .. })
        ));
        assert!(matches!(
            dispatch_decode_play_c2s(play::MovePlayerStatusOnly::PACKET_ID, &[1, 0]),
            Err(ProtocolError::TrailingBytes { remaining: 1, .. })
        ));
    }

    #[test]
    fn duplicate_suggestion_trait_witnesses() {
        use crate::packets::{
            chat_commands::CommandSuggestion, vanilla_play::CommandSuggestionC2S,
        };
        assert_eq!(
            <CommandSuggestion as ServerboundPacket>::PACKET_ID,
            <CommandSuggestionC2S as ServerboundPacket>::PACKET_ID
        );
        let body = suggestion_fixture();
        let a = CommandSuggestion::decode(&mut PacketReader::new(&body)).unwrap();
        let b = CommandSuggestionC2S::decode(&mut PacketReader::new(&body)).unwrap();
        assert_eq!(a.transaction_id, b.id);
        assert_eq!(a.command, b.command);
        for cut in 0..body.len() {
            assert!(decode_exact::<CommandSuggestion>(&body[..cut]).is_err());
            assert!(decode_exact::<CommandSuggestionC2S>(&body[..cut]).is_err());
        }
    }

    #[test]
    fn malformed_discriminants_and_negative_lengths_reject() {
        for (id, bytes) in [
            (vanilla_play::ChangeGameModeC2S::PACKET_ID, vec![4]),
            (inventory::SetCarriedItemC2S::PACKET_ID, vec![0, 9]),
            (
                inventory::Attack::PACKET_ID,
                vec![0xff, 0xff, 0xff, 0xff, 0x0f],
            ),
            (
                inventory::UseItem::PACKET_ID,
                [vec![2, 1], rotation_fixture()].concat(),
            ),
            (
                play_c2s_inventory_recipe::ContainerSlotStateChangedC2S::PACKET_ID,
                vec![1, 1, 2],
            ),
            (
                play_c2s_blocks_books::EditBookC2S::PACKET_ID,
                vec![0, 0xff, 0xff, 0xff, 0xff, 0x0f],
            ),
        ] {
            assert!(
                dispatch_decode_play_c2s(id, &bytes).is_err(),
                "accepted malformed id {id}"
            );
        }
    }

    #[test]
    fn open_custom_payload_tail_is_not_false_trailing() {
        use crate::types::Identifier;
        let id = play_c2s_session_chat::CustomPayloadC2S::PACKET_ID;
        let header = utf("minecraft:brand");
        let brand_wire = [header.clone(), utf("vanilla")].concat();
        assert!(dispatch_decode_play_c2s(id, &header).is_ok());
        assert!(dispatch_decode_play_c2s(id, &brand_wire).is_ok());
        assert!(
            dispatch_decode_play_c2s(id, &[utf("fixture:channel"), vec![0x11, 0x22]].concat())
                .is_ok()
        );
        assert!(dispatch_decode_play_c2s(id, &header[..header.len() - 1]).is_err());
        assert!(dispatch_decode_play_c2s(id, &[1, 0xff]).is_err());
        assert!(
            dispatch_decode_play_c2s(id, &[header.clone(), vec![0u8; 32_768]].concat()).is_err()
        );
        let decoded =
            play_c2s_session_chat::CustomPayloadC2S::decode(&mut PacketReader::new(&brand_wire))
                .unwrap();
        let brand_id = Identifier::minecraft("brand").unwrap();
        let brand_text = decoded
            .decode_registered(&brand_id, |r| r.read_string(32767))
            .unwrap();
        assert_eq!(brand_text, "vanilla");
        let trailing_brand = [brand_wire, vec![0xaa]].concat();
        let decoded_trailing = play_c2s_session_chat::CustomPayloadC2S::decode(
            &mut PacketReader::new(&trailing_brand),
        )
        .unwrap();
        assert!(
            decoded_trailing
                .decode_registered(&brand_id, |r| r.read_string(32767))
                .is_err()
        );
    }

    #[test]
    fn registry_requests_accept_official_26_3_and_reject_invalid() {
        let rule_id = play_c2s_world_vehicles::ServerboundSetGameRule::PACKET_ID;
        let debug_id = play_c2s_world_vehicles::ServerboundDebugSubscriptionRequest::PACKET_ID;
        assert!(dispatch_decode_play_c2s(rule_id, &[0]).is_ok());
        assert!(dispatch_decode_play_c2s(debug_id, &[0]).is_ok());
        let valid_rule = [vec![1], utf("minecraft:keep_inventory"), utf("true")].concat();
        assert!(dispatch_decode_play_c2s(rule_id, &valid_rule).is_ok());
        let bad_rule = [vec![1], utf("minecraft:unknown_rule"), utf("true")].concat();
        assert!(dispatch_decode_play_c2s(rule_id, &bad_rule).is_err());
        assert!(dispatch_decode_play_c2s(debug_id, &[2, 0, 14]).is_ok());
        assert!(dispatch_decode_play_c2s(debug_id, &[1, 16]).is_err());
        assert!(dispatch_decode_play_c2s(debug_id, &[2, 0, 0]).is_err());
        assert!(dispatch_decode_play_c2s(debug_id, &[1, 0xff, 0xff, 0xff, 0xff, 0x0f]).is_err());
    }

    #[test]
    fn matrix_reports_known_nested_and_optional_tail_gaps() {
        let report = inspect_play_c2s_decode_matrix().unwrap();
        assert!(
            report
                .failures
                .iter()
                .any(|i| i.id == play::PlayClientInformation::PACKET_ID
                    && i.detail.contains("mandatory prefix"))
        );
        assert!(
            !report
                .failures
                .iter()
                .any(|i| i.id == play::PlayCustomClickAction::PACKET_ID)
        );
    }
}
