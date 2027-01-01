#![forbid(unsafe_code)]
//! Local Play S2C catalog and fixture matrix for protocol 777.
//!
//! Descriptor order comes from the pinned verification report, not source
//! declaration order. A local codec/framing roundtrip is not Java semantic
//! parity or a native publication route. Missing nested adapters remain HOLD.

use crate::generated;
use crate::nbt::NbtTag;
use crate::packets::{
    ClientboundPacket, chat_commands as chat, chunk, display, hud_audio as hud, inventory,
    multiplayer, nested_codecs_verified_b as nested_b, play, play_ext,
    play_s2c_chat_screens as screens, play_s2c_combat_effects as combat,
    play_s2c_common_links as links, play_s2c_debug_test as debug,
    play_s2c_entities_motion as motion, play_s2c_items_trade_map as items_map,
    play_s2c_scoreboard_border as scoreboard, play_s2c_world_blocks as world, vanilla_play,
};
use crate::{
    Angle, BlockPos, Identifier, PacketDirection, PacketFramer, PacketReader, ProtocolError,
    ProtocolResult, ProtocolState,
};
use bytes::BytesMut;
use glam::DVec3;
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayS2CDescriptor {
    pub id: i32,
    pub name: &'static str,
    pub type_name: &'static str,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatrixCoverage {
    TypedBodyRoundTrip,
    FixtureFieldRoundTrip,
    Blocked,
    Failed,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PacketMatrixRow {
    pub descriptor: PlayS2CDescriptor,
    pub coverage: MatrixCoverage,
    pub body_bytes: Option<usize>,
    pub strict_rejection_exercised: bool,
    pub note: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PacketMatrixReport {
    pub rows: Vec<PacketMatrixRow>,
    // Source flags come from the actual compiled generated_protocol.rs.
    pub packets_report_loaded: bool,
    pub all_official_reports_loaded: bool,
}
impl PacketMatrixReport {
    pub fn successful(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| {
                matches!(
                    r.coverage,
                    MatrixCoverage::TypedBodyRoundTrip | MatrixCoverage::FixtureFieldRoundTrip
                )
            })
            .count()
    }
    pub fn blocked(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| r.coverage == MatrixCoverage::Blocked)
            .count()
    }
    pub fn failed(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| r.coverage == MatrixCoverage::Failed)
            .count()
    }
}

struct FixtureResult {
    coverage: MatrixCoverage,
    body_bytes: Option<usize>,
    strict_rejection_exercised: bool,
    note: &'static str,
}
type Exercise = fn() -> Result<FixtureResult, String>;
#[derive(Clone, Copy)]
struct Case {
    descriptor: PlayS2CDescriptor,
    state: ProtocolState,
    trait_bound: bool,
    exercise: Exercise,
}
const fn descriptor<T: ClientboundPacket>(
    name: &'static str,
    type_name: &'static str,
) -> PlayS2CDescriptor {
    PlayS2CDescriptor {
        id: T::PACKET_ID,
        name,
        type_name,
    }
}
macro_rules! packet_case {
    ($ty:ty, $name:literal, $exercise:ident) => {
        Case {
            descriptor: descriptor::<$ty>($name, stringify!($ty)),
            state: <$ty as ClientboundPacket>::STATE,
            trait_bound: true,
            exercise: $exercise,
        }
    };
}

const GROUP_CASES: [Case; 48] = [
    packet_case!(play::BundleDelimiter, "minecraft:bundle_delimiter", bundle),
    packet_case!(display::AddEntity, "minecraft:add_entity", add_entity),
    packet_case!(multiplayer::Animate, "minecraft:animate", animate),
    packet_case!(combat::AwardStatsS2C, "minecraft:award_stats", award_stats),
    packet_case!(
        play::BlockChangedAck,
        "minecraft:block_changed_ack",
        block_ack
    ),
    packet_case!(
        play_ext::BlockDestruction,
        "minecraft:block_destruction",
        block_destruction
    ),
    packet_case!(
        world::BlockEntityData,
        "minecraft:block_entity_data",
        block_entity_verified
    ),
    packet_case!(
        world::BlockEvent,
        "minecraft:block_event",
        block_event_verified
    ),
    packet_case!(play::BlockUpdate, "minecraft:block_update", block_update),
    packet_case!(hud::BossEvent, "minecraft:boss_event", boss_event),
    packet_case!(
        scoreboard::ChangeDifficultyS2C,
        "minecraft:change_difficulty",
        difficulty_verified
    ),
    packet_case!(
        play::ChunkBatchFinished,
        "minecraft:chunk_batch_finished",
        chunk_batch_finished
    ),
    packet_case!(
        play::ChunkBatchStart,
        "minecraft:chunk_batch_start",
        chunk_batch_start
    ),
    packet_case!(
        world::ChunksBiomes,
        "minecraft:chunks_biomes",
        chunk_biomes_verified
    ),
    packet_case!(hud::ClearTitles, "minecraft:clear_titles", clear_titles),
    packet_case!(
        chat::CommandSuggestions,
        "minecraft:command_suggestions",
        command_suggestions
    ),
    packet_case!(chat::Commands, "minecraft:commands", commands),
    packet_case!(
        inventory::ContainerCloseS2C,
        "minecraft:container_close",
        container_close
    ),
    packet_case!(
        inventory::ContainerSetContent,
        "minecraft:container_set_content",
        container_content
    ),
    packet_case!(
        inventory::ContainerSetData,
        "minecraft:container_set_data",
        container_data
    ),
    packet_case!(
        inventory::ContainerSetSlot,
        "minecraft:container_set_slot",
        container_slot
    ),
    packet_case!(
        links::ClientboundCookieRequest,
        "minecraft:cookie_request",
        cookie_request
    ),
    packet_case!(combat::CooldownS2C, "minecraft:cooldown", cooldown),
    packet_case!(
        screens::ClientboundCustomChatCompletions,
        "minecraft:custom_chat_completions",
        completions_verified
    ),
    packet_case!(
        links::ClientboundCustomPayload,
        "minecraft:custom_payload",
        custom_payload
    ),
    packet_case!(
        combat::DamageEventS2C,
        "minecraft:damage_event",
        damage_event
    ),
    packet_case!(
        debug::DebugBlockValue,
        "minecraft:debug/block_value",
        debug_block_verified
    ),
    packet_case!(
        debug::DebugChunkValue,
        "minecraft:debug/chunk_value",
        debug_chunk_verified
    ),
    packet_case!(
        debug::DebugEntityValue,
        "minecraft:debug/entity_value",
        debug_entity_verified
    ),
    packet_case!(
        debug::DebugEvent,
        "minecraft:debug/event",
        debug_event_verified
    ),
    packet_case!(
        debug::DebugSample,
        "minecraft:debug_sample",
        debug_sample_verified
    ),
    packet_case!(
        screens::ClientboundDeleteChat,
        "minecraft:delete_chat",
        delete_chat_verified
    ),
    packet_case!(play::PlayDisconnect, "minecraft:disconnect", disconnect),
    packet_case!(
        chat::DisguisedChat,
        "minecraft:disguised_chat",
        disguised_chat
    ),
    packet_case!(
        multiplayer::EntityEvent,
        "minecraft:entity_event",
        entity_event
    ),
    packet_case!(
        motion::EntityPositionSync,
        "minecraft:entity_position_sync",
        position_sync_verified
    ),
    packet_case!(world::Explode, "minecraft:explode", explode_verified),
    packet_case!(
        world::AddTransientBlock,
        "minecraft:add_transient_block",
        transient_block_verified
    ),
    packet_case!(
        play::ForgetLevelChunk,
        "minecraft:forget_level_chunk",
        forget_chunk
    ),
    packet_case!(play::GameEvent, "minecraft:game_event", game_event),
    packet_case!(
        scoreboard::GameRuleValuesS2C,
        "minecraft:game_rule_values",
        game_rules_verified
    ),
    packet_case!(
        debug::GameTestHighlightPos,
        "minecraft:game_test_highlight_pos",
        game_test_highlight_verified
    ),
    packet_case!(
        inventory::MountScreenOpen,
        "minecraft:mount_screen_open",
        mount_screen
    ),
    packet_case!(
        multiplayer::HurtAnimation,
        "minecraft:hurt_animation",
        hurt_animation
    ),
    packet_case!(
        play_ext::InitializeBorder,
        "minecraft:initialize_border",
        initialize_border
    ),
    packet_case!(play::PlayKeepAliveS2C, "minecraft:keep_alive", keep_alive),
    packet_case!(
        chunk::ChunkPacketData,
        "minecraft:level_chunk_with_light",
        level_chunk
    ),
    packet_case!(world::LevelEvent, "minecraft:level_event", level_event),
];

const fn group_descriptors() -> [PlayS2CDescriptor; 48] {
    let mut entries = [GROUP_CASES[0].descriptor; 48];
    let mut index = 0;
    while index < entries.len() {
        entries[index] = GROUP_CASES[index].descriptor;
        index += 1;
    }
    entries
}
/// Exactly report Play Clientbound IDs 0..=47. Each ID is the packet's
/// real trait constant, including explicitly gated complex packet types.
pub const PLAY_S2C_GROUP_A: [PlayS2CDescriptor; 48] = group_descriptors();

// All packet-bearing types declared by the four requested modules. The
// checked mount wrapper has an inherent ID and encode_body, not a second
// ClientboundPacket implementation; its native container codec is gated.
const NAMED_MODULE_CASES: [Case; 34] = [
    packet_case!(
        screens::ClientboundCustomChatCompletions,
        "minecraft:custom_chat_completions",
        completions_verified
    ),
    packet_case!(
        screens::ClientboundDeleteChat,
        "minecraft:delete_chat",
        delete_chat_verified
    ),
    packet_case!(
        screens::ClientboundPlayerChat,
        "minecraft:player_chat",
        player_chat_verified
    ),
    Case {
        descriptor: PlayS2CDescriptor {
            id: screens::ClientboundMountScreenOpen::PACKET_ID,
            name: "minecraft:mount_screen_open",
            type_name: "screens::ClientboundMountScreenOpen",
        },
        state: ProtocolState::Play,
        trait_bound: false,
        exercise: checked_mount_verified,
    },
    packet_case!(
        screens::ClientboundOpenBook,
        "minecraft:open_book",
        open_book_verified
    ),
    packet_case!(
        screens::ClientboundOpenSignEditor,
        "minecraft:open_sign_editor",
        sign_editor_verified
    ),
    packet_case!(combat::AwardStatsS2C, "minecraft:award_stats", award_stats),
    packet_case!(combat::CooldownS2C, "minecraft:cooldown", cooldown),
    packet_case!(
        combat::DamageEventS2C,
        "minecraft:damage_event",
        damage_event
    ),
    packet_case!(
        combat::PlayerCombatEndS2C,
        "minecraft:player_combat_end",
        combat_end
    ),
    packet_case!(
        combat::PlayerCombatEnterS2C,
        "minecraft:player_combat_enter",
        combat_enter
    ),
    packet_case!(
        combat::PlayerCombatKillS2C,
        "minecraft:player_combat_kill",
        combat_kill
    ),
    packet_case!(
        combat::RemoveMobEffectS2C,
        "minecraft:remove_mob_effect",
        remove_effect
    ),
    packet_case!(
        combat::UpdateMobEffectS2C,
        "minecraft:update_mob_effect",
        update_effect_verified
    ),
    packet_case!(
        combat::SwingAnimationS2C,
        "minecraft:swing_animation",
        swing_animation
    ),
    packet_case!(
        combat::TakeItemEntityS2C,
        "minecraft:take_item_entity",
        take_item
    ),
    packet_case!(
        links::ClientboundCookieRequest,
        "minecraft:cookie_request",
        cookie_request
    ),
    packet_case!(
        links::ClientboundStoreCookie,
        "minecraft:store_cookie",
        store_cookie_verified
    ),
    packet_case!(
        links::ClientboundCustomPayload,
        "minecraft:custom_payload",
        custom_payload
    ),
    packet_case!(links::ClientboundPing, "minecraft:ping", ping),
    packet_case!(
        links::ClientboundPongResponse,
        "minecraft:pong_response",
        pong
    ),
    packet_case!(
        links::ClientboundStartConfiguration,
        "minecraft:start_configuration",
        start_configuration
    ),
    packet_case!(
        links::ClientboundLowDiskSpaceWarning,
        "minecraft:low_disk_space_warning",
        low_disk_warning
    ),
    packet_case!(
        links::ClientboundServerData,
        "minecraft:server_data",
        server_data_verified
    ),
    packet_case!(
        links::ClientboundServerLinks,
        "minecraft:server_links",
        server_links_verified
    ),
    packet_case!(
        links::ClientboundCustomReportDetails,
        "minecraft:custom_report_details",
        report_details
    ),
    packet_case!(
        links::ClientboundPostEffects,
        "minecraft:post_effects",
        post_effects
    ),
    packet_case!(
        debug::DebugBlockValue,
        "minecraft:debug/block_value",
        debug_block_verified
    ),
    packet_case!(
        debug::DebugChunkValue,
        "minecraft:debug/chunk_value",
        debug_chunk_verified
    ),
    packet_case!(
        debug::DebugEntityValue,
        "minecraft:debug/entity_value",
        debug_entity_verified
    ),
    packet_case!(
        debug::DebugEvent,
        "minecraft:debug/event",
        debug_event_verified
    ),
    packet_case!(
        debug::DebugSample,
        "minecraft:debug_sample",
        debug_sample_verified
    ),
    packet_case!(
        debug::GameTestHighlightPos,
        "minecraft:game_test_highlight_pos",
        game_test_highlight_verified
    ),
    packet_case!(
        debug::TestInstanceBlockStatus,
        "minecraft:test_instance_block_status",
        test_instance_verified
    ),
];

fn verify_case(case: &Case) -> Result<(), String> {
    let d = case.descriptor;
    if case.state != ProtocolState::Play || d.id < 0 {
        return Err(format!("{}: invalid state or ID", d.name));
    }
    if generated::packet_id(ProtocolState::Play, PacketDirection::Clientbound, d.name) != Some(d.id)
    {
        return Err(format!(
            "{}: generated packet ID mismatch ({})",
            d.name, d.id
        ));
    }
    if generated::packet_name(ProtocolState::Play, PacketDirection::Clientbound, d.id)
        != Some(d.name)
    {
        return Err(format!(
            "{}: generated reverse lookup mismatch ({})",
            d.name, d.id
        ));
    }
    Ok(())
}
pub fn verify_play_s2c_group_a() -> Result<usize, String> {
    let mut ids = BTreeSet::new();
    let mut names = BTreeSet::new();
    for (index, case) in GROUP_CASES.iter().enumerate() {
        let d = case.descriptor;
        verify_case(case)?;
        if !case.trait_bound || d.id != index as i32 || !ids.insert(d.id) || !names.insert(d.name) {
            return Err(format!(
                "group A position {index}: duplicate or incorrect ID/name/type {}",
                d.name
            ));
        }
    }
    Ok(ids.len())
}
pub fn verify_named_module_catalog() -> Result<usize, String> {
    let mut types = BTreeSet::new();
    for case in &NAMED_MODULE_CASES {
        verify_case(case)?;
        if !types.insert(case.descriptor.type_name) {
            return Err(format!(
                "duplicate named-module type {}",
                case.descriptor.type_name
            ));
        }
    }
    Ok(types.len())
}
fn matrix(cases: &[Case]) -> PacketMatrixReport {
    let rows = cases
        .iter()
        .map(|case| {
            let result = (case.exercise)();
            match result {
                Ok(r) => PacketMatrixRow {
                    descriptor: case.descriptor,
                    coverage: r.coverage,
                    body_bytes: r.body_bytes,
                    strict_rejection_exercised: r.strict_rejection_exercised,
                    note: r.note.to_owned(),
                },
                Err(note) => PacketMatrixRow {
                    descriptor: case.descriptor,
                    coverage: MatrixCoverage::Failed,
                    body_bytes: None,
                    strict_rejection_exercised: false,
                    note,
                },
            }
        })
        .collect();
    PacketMatrixReport {
        rows,
        packets_report_loaded: generated::REPORTS_PACKETS_LOADED,
        all_official_reports_loaded: generated::FROM_OFFICIAL_REPORTS,
    }
}
/// Executes all locally constructible real packet codecs, collects gaps and
/// errors separately, and checks both compressed and plain transport frames.
pub fn play_s2c_group_a_matrix_report() -> Result<PacketMatrixReport, String> {
    verify_play_s2c_group_a()?;
    Ok(matrix(&GROUP_CASES))
}
pub fn named_module_matrix_report() -> Result<PacketMatrixReport, String> {
    verify_named_module_catalog()?;
    Ok(matrix(&NAMED_MODULE_CASES))
}
/// Strict acceptance: an unavailable nested/body codec is not a pass.
pub fn run_play_s2c_group_a_encode_matrix() -> Result<usize, String> {
    let result = play_s2c_group_a_matrix_report()?;
    if result.successful() != result.rows.len() {
        let gaps = result
            .rows
            .iter()
            .filter(|r| matches!(r.coverage, MatrixCoverage::Blocked | MatrixCoverage::Failed))
            .map(|r| format!("{}:{}:{:?}", r.descriptor.id, r.descriptor.name, r.coverage))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "group A local matrix HOLD: {}/{} success, {} blocked, {} failed: {gaps}",
            result.successful(),
            result.rows.len(),
            result.blocked(),
            result.failed()
        ));
    }
    Ok(result.successful())
}

fn proto<T>(result: ProtocolResult<T>) -> Result<T, String> {
    result.map_err(|e| e.to_string())
}
fn check(condition: bool, kind: &'static str) -> ProtocolResult<()> {
    if !condition {
        return Err(ProtocolError::InvalidDiscriminant { kind, value: -1 });
    }
    Ok(())
}
fn raw_fixture<P: ClientboundPacket>(
    packet: &P,
    expected: Option<&[u8]>,
) -> Result<BytesMut, String> {
    if P::STATE != ProtocolState::Play {
        return Err("fixture has wrong protocol state".into());
    }
    let mut body = BytesMut::new();
    proto(packet.encode(&mut body))?;
    if expected.is_some_and(|v| v != body.as_ref()) {
        return Err(format!("packet {} fixture bytes differ", P::PACKET_ID));
    }
    // Test the typed production framer, no handwritten substitute. Every body
    // is transported both plain and compressed with an incomplete first read.
    for threshold in [None, Some(0)] {
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(threshold);
        let mut wire = BytesMut::new();
        proto(framer.encode_packet(packet, &mut wire))?;
        if wire.len() < 2 {
            return Err("invalid short frame".into());
        }
        let rest = wire.split_off(1);
        let prefix = wire.clone();
        if proto(framer.try_decode_frame(&mut wire))?.is_some() || wire != prefix {
            return Err("incomplete frame consumed or accepted".into());
        }
        wire.extend_from_slice(&rest);
        let decoded = proto(framer.try_decode_frame(&mut wire))?
            .ok_or_else(|| "complete frame was not decoded".to_owned())?;
        if decoded.id != P::PACKET_ID
            || decoded.payload.as_ref() != body.as_ref()
            || !wire.is_empty()
        {
            return Err(format!(
                "packet {} frame ID/body/trailing mismatch",
                P::PACKET_ID
            ));
        }
    }
    Ok(body)
}
fn roundtrip<P: ClientboundPacket>(
    packet: P,
    read: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<P>,
    expected: Option<&[u8]>,
    coverage: MatrixCoverage,
    note: &'static str,
) -> Result<FixtureResult, String> {
    let body = raw_fixture(&packet, expected)?;
    let mut reader = PacketReader::new(&body);
    let decoded = proto(read(&mut reader))?;
    if !reader.is_empty() {
        return Err(format!(
            "packet {} decoder left trailing bytes",
            P::PACKET_ID
        ));
    }
    let mut reconstructed = BytesMut::new();
    proto(decoded.encode(&mut reconstructed))?;
    if reconstructed != body {
        return Err(format!("packet {} re-encode mismatch", P::PACKET_ID));
    }
    Ok(FixtureResult {
        coverage,
        body_bytes: Some(body.len()),
        strict_rejection_exercised: false,
        note,
    })
}
fn typed<P: ClientboundPacket>(
    packet: P,
    read: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<P>,
    expected: Option<&[u8]>,
    note: &'static str,
) -> Result<FixtureResult, String> {
    roundtrip(
        packet,
        read,
        expected,
        MatrixCoverage::TypedBodyRoundTrip,
        note,
    )
}
fn fields<P: ClientboundPacket>(
    packet: P,
    read: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<P>,
    expected: Option<&[u8]>,
    note: &'static str,
) -> Result<FixtureResult, String> {
    roundtrip(
        packet,
        read,
        expected,
        MatrixCoverage::FixtureFieldRoundTrip,
        note,
    )
}
fn exact_reader<P>(
    r: &mut PacketReader<'_>,
    read: impl FnOnce(&[u8]) -> ProtocolResult<P>,
) -> ProtocolResult<P> {
    let remaining = r.remaining();
    read(r.read_bytes(remaining)?)
}

fn bundle() -> Result<FixtureResult, String> {
    fields(
        play::BundleDelimiter,
        |_| Ok(play::BundleDelimiter),
        Some(&[]),
        "unit body; bundle sequencing not tested",
    )
}
fn add_entity() -> Result<FixtureResult, String> {
    let mut p =
        display::AddEntity::item_display(130, Uuid::from_u128(1), DVec3::new(-1.25, 64.0, 2.0));
    p.pitch = Angle(12);
    p.yaw = Angle(34);
    p.head_yaw = Angle(56);
    fields(
        p,
        |r| {
            Ok(display::AddEntity {
                entity_id: r.read_varint()?,
                entity_uuid: r.read_uuid()?,
                entity_type: r.read_varint()?,
                position: r.read_dvec3()?,
                velocity: r.read_lp_vec3()?,
                pitch: r.read_angle()?,
                yaw: r.read_angle()?,
                head_yaw: r.read_angle()?,
                data: r.read_varint()?,
            })
        },
        None,
        "read exact declared fields using actual primitives; zero velocity fixture",
    )
}
fn animate() -> Result<FixtureResult, String> {
    typed(
        multiplayer::Animate {
            entity_id: 130,
            action: 3,
        },
        multiplayer::Animate::decode_body,
        Some(&[0x82, 1, 3]),
        "local typed decoder",
    )
}
fn award_stats() -> Result<FixtureResult, String> {
    let key = proto(combat::StatKey::new(combat::StatIdentity {
        stat_type_id: 8,
        value_id: 0,
    }))?;
    let p = combat::AwardStatsS2C {
        stats: vec![combat::StatEntry { key, value: 300 }],
    };
    if combat::AwardStatsS2C::decode(&mut PacketReader::new(&[1, 8, 78, 1])).is_ok() {
        return Err("out-of-range custom stat unexpectedly accepted".into());
    }
    typed(
        p,
        combat::AwardStatsS2C::decode,
        Some(&[1, 8, 0, 0xac, 2]),
        "verified 26.3 Stat.STREAM_CODEC (9 stat types, bounded registries)",
    )
}
fn block_ack() -> Result<FixtureResult, String> {
    typed(
        play::BlockChangedAck { sequence: 130 },
        play::BlockChangedAck::decode,
        Some(&[0x82, 1]),
        "local typed decoder",
    )
}
fn block_destruction() -> Result<FixtureResult, String> {
    typed(
        play_ext::BlockDestruction {
            breaker_entity_id: 130,
            pos: BlockPos::new(-3, 70, 9),
            stage: 7,
        },
        |r| exact_reader(r, play_ext::BlockDestruction::decode_payload),
        None,
        "local exact payload decoder",
    )
}
fn block_entity_verified() -> Result<FixtureResult, String> {
    let type_id = generated::registries::block_entity_type::CHEST;
    let p = proto(world::BlockEntityData::prepare(world::BlockEntityFields {
        pos: BlockPos::new(0, 0, 0),
        type_id,
        tag: crate::nbt::NbtCompound::new().with("x", NbtTag::Int(42)),
    }))?;
    typed(
        p,
        world::BlockEntityData::decode_body,
        None,
        "actual registry VarInt plus anonymous trusted compound; no native send",
    )
}

fn block_event_verified() -> Result<FixtureResult, String> {
    let p = proto(world::BlockEvent::prepare(world::BlockEventFields {
        pos: BlockPos::new(0, 0, 0),
        b0: 200,
        b1: 255,
        block_id: 149,
    }))?;
    typed(
        p,
        world::BlockEvent::decode_body,
        Some(&[0, 0, 0, 0, 0, 0, 0, 0, 200, 255, 0x95, 1]),
        "actual piston registry VarInt; typed wire only, native send NOT_RUN",
    )
}

fn block_update() -> Result<FixtureResult, String> {
    typed(
        play::BlockUpdate {
            pos: BlockPos::new(-3, 70, 9),
            block_state_id: generated::blocks::AIR,
        },
        play::BlockUpdate::decode,
        None,
        "local typed decoder with generated AIR",
    )
}
fn boss_event() -> Result<FixtureResult, String> {
    typed(
        hud::BossEvent {
            id: Uuid::from_u128(1),
            operation: hud::BossOperation::UpdateProgress(0.5),
        },
        hud::BossEvent::decode_body,
        None,
        "progress branch; other operation branches not covered here",
    )
}
fn difficulty_verified() -> Result<FixtureResult, String> {
    let p = proto(scoreboard::ChangeDifficultyS2C::new(2, true))?;
    if scoreboard::ChangeDifficultyS2C::decode_body(&mut PacketReader::new(&[4, 0])).is_ok() {
        return Err("out-of-range difficulty unexpectedly accepted".into());
    }
    typed(
        p,
        scoreboard::ChangeDifficultyS2C::decode_body,
        Some(&[2, 1]),
        "verified 26.3 Difficulty VarInt + locked bool",
    )
}
fn chunk_batch_finished() -> Result<FixtureResult, String> {
    fields(
        play::ChunkBatchFinished { batch_size: 130 },
        |r| {
            Ok(play::ChunkBatchFinished {
                batch_size: r.read_varint()?,
            })
        },
        Some(&[0x82, 1]),
        "single field decoded with PacketReader",
    )
}
fn chunk_batch_start() -> Result<FixtureResult, String> {
    fields(
        play::ChunkBatchStart,
        |_| Ok(play::ChunkBatchStart),
        Some(&[]),
        "unit body",
    )
}
fn chunk_biomes_verified() -> Result<FixtureResult, String> {
    let rules = world::PaletteRules {
        cells: 64,
        min_indirect: 1,
        max_indirect: 3,
        global_bits: 7,
    };
    // One synthetic dimension section with an explicitly supplied biome ID.
    // Java byte-array framing and packed ChunkPos are verified; negotiation
    // and real chunk delivery are separate from this wire regression.
    let valid = |id| id == 1;
    let entry = proto(world::ChunkBiomeData::from_sections(
        -2,
        5,
        vec![world::PalettedPayload::Single(1)],
        1,
        rules,
        &valid,
    ))?;
    let p = proto(world::ChunksBiomes::prepare(vec![entry]))?;
    typed(
        p,
        |r| world::ChunksBiomes::decode_body(r, 1, rules, &valid),
        Some(&[1, 0, 0, 0, 5, 0xff, 0xff, 0xff, 0xfe, 2, 0, 1]),
        "verified packed ChunkPos and byteArray; one local palette section",
    )
}

fn clear_titles() -> Result<FixtureResult, String> {
    typed(
        hud::ClearTitles { reset_times: true },
        hud::ClearTitles::decode_body,
        Some(&[1]),
        "local typed decoder",
    )
}
fn command_suggestions() -> Result<FixtureResult, String> {
    typed(
        chat::CommandSuggestions {
            transaction_id: 7,
            start: 1,
            length: 2,
            matches: vec![chat::SuggestionMatch {
                text: "example".into(),
                tooltip: None,
            }],
        },
        chat::CommandSuggestions::decode_body,
        None,
        "single suggestion, absent tooltip",
    )
}
fn commands() -> Result<FixtureResult, String> {
    let p = proto(chat::Commands::new_26_3(
        vec![
            chat::CommandNode {
                kind: chat::CommandNodeKind::Root,
                executable: false,
                restricted: false,
                children: vec![1],
                redirect: None,
            },
            chat::CommandNode {
                kind: chat::CommandNodeKind::Literal {
                    name: "example".into(),
                },
                executable: true,
                restricted: false,
                children: Vec::new(),
                redirect: None,
            },
        ],
        0,
    ))?;
    typed(
        p,
        chat::Commands::decode_26_3,
        None,
        "root and literal; Brigadier parser variants not exercised",
    )
}
fn container_close() -> Result<FixtureResult, String> {
    typed(
        inventory::ContainerCloseS2C { container_id: 130 },
        inventory::ContainerCloseS2C::decode_body,
        Some(&[0x82, 1]),
        "local container ID convention",
    )
}
fn container_content() -> Result<FixtureResult, String> {
    typed(
        inventory::ContainerSetContent {
            container_id: 2,
            state_id: 130,
            items: vec![inventory::ItemStack::Empty],
            carried_item: inventory::ItemStack::Empty,
        },
        inventory::ContainerSetContent::decode_body,
        Some(&[2, 0x82, 1, 1, 0, 0]),
        "empty stack branch; native component registry not covered",
    )
}
fn container_data() -> Result<FixtureResult, String> {
    typed(
        inventory::ContainerSetData {
            container_id: 2,
            property: 1,
            value: -3,
        },
        inventory::ContainerSetData::decode_body,
        Some(&[2, 0, 1, 0xff, 0xfd]),
        "local typed decoder",
    )
}
fn container_slot() -> Result<FixtureResult, String> {
    typed(
        inventory::ContainerSetSlot {
            container_id: 2,
            state_id: 130,
            slot: -1,
            item: inventory::ItemStack::Empty,
        },
        inventory::ContainerSetSlot::decode_body,
        Some(&[2, 0x82, 1, 0xff, 0xff, 0]),
        "empty stack only",
    )
}
fn cookie_request() -> Result<FixtureResult, String> {
    typed(
        links::ClientboundCookieRequest {
            key: proto(Identifier::new("test", "matrix"))?,
        },
        links::ClientboundCookieRequest::decode_body,
        Some(b"\x0btest:matrix"),
        "synthetic key only; no cookie access or request sent",
    )
}
fn cooldown() -> Result<FixtureResult, String> {
    typed(
        combat::CooldownS2C {
            cooldown_group: proto(Identifier::new("test", "matrix"))?,
            duration: 130,
        },
        combat::CooldownS2C::decode,
        Some(b"\x0btest:matrix\x82\x01"),
        "local identifier group codec",
    )
}
fn completions_verified() -> Result<FixtureResult, String> {
    let p = proto(screens::ClientboundCustomChatCompletions::new(
        screens::CompletionActionView::Add,
        vec!["example".into()],
    ))?;
    typed(
        p,
        screens::ClientboundCustomChatCompletions::decode_body,
        Some(b"\x00\x01\x07example"),
        "verified 26.3 CustomChatCompletions action + UTF-8 list",
    )
}
fn custom_payload() -> Result<FixtureResult, String> {
    typed(
        links::ClientboundCustomPayload {
            channel: proto(Identifier::new("test", "matrix"))?,
            data: vec![0x81, 0, 0xfe],
        },
        links::ClientboundCustomPayload::decode_body,
        Some(b"\x0btest:matrix\x81\x00\xfe"),
        "opaque envelope only; no registered channel semantics or dispatch",
    )
}
fn damage_event() -> Result<FixtureResult, String> {
    typed(
        combat::DamageEventS2C {
            entity_id: 130,
            source_type_id: 2,
            source_cause_id: Some(8),
            source_direct_id: None,
            source_position: Some([1.25, 2.5, -3.75]),
        },
        combat::DamageEventS2C::decode,
        None,
        "optional entity IDs and position present; game event only",
    )
}
fn debug_block_verified() -> Result<FixtureResult, String> {
    let p = debug::DebugBlockValue {
        block_pos: proto(debug::PackedBlockPosition::new(1, 2, 3))?,
        update: debug::DebugUpdateWire {
            subscription_id: 10,
            value: Some(debug::DebugValueWire::VillageSection),
        },
    };
    if debug::DebugBlockValue::<debug::DebugUpdateWire>::decode_exact(&[
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ])
    .is_ok()
    {
        return Err("DebugSubscription ID 0 (null codec) unexpectedly accepted".into());
    }
    typed(
        p,
        |r| {
            exact_reader(
                r,
                debug::DebugBlockValue::<debug::DebugUpdateWire>::decode_exact,
            )
        },
        Some(&[0, 0, 0, 0x40, 0, 0, 0x30, 2, 10, 1]),
        "verified 26.3 DebugBlockValue (IDs 1..=15; ID 0 rejected)",
    )
}
fn debug_chunk_verified() -> Result<FixtureResult, String> {
    let p = debug::DebugChunkValue {
        chunk_pos: [-3, 4],
        update: debug::DebugUpdateWire {
            subscription_id: 1,
            value: None,
        },
    };
    typed(
        p,
        |r| {
            exact_reader(
                r,
                debug::DebugChunkValue::<[i32; 2], debug::DebugUpdateWire>::decode_exact,
            )
        },
        Some(&[0, 0, 0, 4, 0xff, 0xff, 0xff, 0xfd, 1, 0]),
        "verified 26.3 DebugChunkValue",
    )
}
fn debug_entity_verified() -> Result<FixtureResult, String> {
    let p = debug::DebugEntityValue {
        entity_id: 300,
        update: debug::DebugUpdateWire {
            subscription_id: 3,
            value: Some(debug::DebugValueWire::Breeze {
                attack_target: Some(7),
                jump_target: None,
            }),
        },
    };
    typed(
        p,
        |r| {
            exact_reader(
                r,
                debug::DebugEntityValue::<debug::DebugUpdateWire>::decode_exact,
            )
        },
        Some(&[0xac, 2, 3, 1, 1, 7, 0]),
        "verified 26.3 DebugEntityValue",
    )
}
fn debug_event_verified() -> Result<FixtureResult, String> {
    let p = debug::DebugEvent {
        event: debug::DebugValueWire::GameEventListener(300),
    };
    if debug::DebugEvent::<debug::DebugValueWire>::decode_exact(&[0, 0, 0, 0, 0, 0, 0, 0, 0])
        .is_ok()
    {
        return Err("DebugEvent ID 0 (null codec) unexpectedly accepted".into());
    }
    typed(
        p,
        |r| exact_reader(r, debug::DebugEvent::<debug::DebugValueWire>::decode_exact),
        Some(&[13, 0xac, 2]),
        "verified 26.3 DebugEvent (IDs 1..=15; ID 0 rejected)",
    )
}
fn debug_sample_verified() -> Result<FixtureResult, String> {
    let p = debug::DebugSample {
        sample: vec![1, -2],
        debug_sample_type_ordinal: 0,
    };
    typed(
        p,
        |r| exact_reader(r, debug::DebugSample::decode_exact),
        Some(&[
            2, 0, 0, 0, 0, 0, 0, 0, 1, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0,
        ]),
        "verified 26.3 DebugSample long[] + RemoteDebugSampleType(0)",
    )
}
fn delete_chat_verified() -> Result<FixtureResult, String> {
    let p = screens::ClientboundDeleteChat {
        message_signature: nested_b::PackedMessageSignature::Cached(0),
    };
    typed(
        p,
        screens::ClientboundDeleteChat::decode_body,
        Some(&[1]),
        "verified 26.3 DeleteChat packed signature",
    )
}
fn disconnect() -> Result<FixtureResult, String> {
    fields(
        play::PlayDisconnect {
            reason: NbtTag::String("matrix".into()),
        },
        |r| {
            Ok(play::PlayDisconnect {
                reason: NbtTag::decode_network(r)?,
            })
        },
        None,
        "literal network NBT fixture",
    )
}
fn disguised_chat() -> Result<FixtureResult, String> {
    typed(
        chat::DisguisedChat {
            message: NbtTag::String("matrix".into()),
            chat_type: chat::ChatTypeBound {
                chat_type_id: 0,
                name: NbtTag::String("fixture".into()),
                target_name: None,
            },
        },
        chat::DisguisedChat::decode_body,
        None,
        "local holder/literal NBT only; actual chat registry unverified",
    )
}
fn entity_event() -> Result<FixtureResult, String> {
    let canonical = multiplayer::EntityEvent {
        entity_id: 130,
        event: 3,
    };
    let alias = vanilla_play::EntityEventS2C {
        entity_id: 130,
        event_id: 3,
    };
    let a = raw_fixture(&canonical, Some(&[0, 0, 0, 130, 3]))?;
    let b = raw_fixture(&alias, Some(&[0, 0, 0, 130, 3]))?;
    if a != b
        || multiplayer::EntityEvent::PACKET_ID
            != <vanilla_play::EntityEventS2C as ClientboundPacket>::PACKET_ID
    {
        return Err("entity_event duplicate trait binding differs on positive fixture".into());
    }
    let alias_result = typed(
        alias,
        vanilla_play::EntityEventS2C::decode_body,
        Some(&[0, 0, 0, 130, 3]),
        "alias positive fixture",
    )?;
    if alias_result.body_bytes != Some(a.len()) {
        return Err("entity_event alias length mismatch".into());
    }
    typed(
        canonical,
        multiplayer::EntityEvent::decode_body,
        Some(&[0, 0, 0, 130, 3]),
        "both real bindings agree on positive fixture; negative admission differs",
    )
}
fn position_sync_verified() -> Result<FixtureResult, String> {
    let p = motion::EntityPositionSync {
        id: 91,
        position: motion::PositionPath::Linear([10.5, 64., -22.25]),
        y_rot: 45.,
        x_rot: -10.,
        on_ground: true,
    };
    let stepped = motion::EntityPositionSync {
        id: 92,
        position: motion::PositionPath::Stepped(vec![
            motion::PositionStep {
                position: [1., 2., 3.],
                tick_offset: 2,
            },
            motion::PositionStep {
                position: [1.5, 2., 3.5],
                tick_offset: 4,
            },
        ]),
        y_rot: 180.,
        x_rot: 0.,
        on_ground: false,
    };
    let second = typed(
        stepped,
        motion::EntityPositionSync::decode_body,
        None,
        "actual stepped PositionPath",
    )?;
    if second.body_bytes != Some(62) {
        return Err("stepped wire length mismatch".into());
    }
    typed(
        p,
        motion::EntityPositionSync::decode_body,
        None,
        "verified Linear and Stepped typed wire; native send NOT_RUN",
    )
}

fn explode_verified() -> Result<FixtureResult, String> {
    let p = proto(world::Explode::prepare(world::ExplodeFields {
        center: [1.5, 64.0, -2.0],
        radius: 4.0,
        block_count: 8,
        player_knockback: Some([0.0, 0.5, 0.0]),
        explosion_particle: world::ExplosionParticle::Simple(25),
        explosion_sound: world::ExplosionSound::Registry(10),
        block_particles: vec![world::WeightedExplosionParticle {
            particle: world::ExplosionParticle::Dust {
                color: 0x112233,
                scale: 1.0,
            },
            scaling: 1.0,
            speed: 0.5,
            weight: 1,
        }],
        play_sound: true,
    }))?;
    typed(
        p,
        world::Explode::decode_body,
        None,
        "verified 26.3 Explode all 8 fields + 128/128 ParticleTypes + WeightedList",
    )
}
fn transient_block_verified() -> Result<FixtureResult, String> {
    let p = proto(world::AddTransientBlock::prepare(
        world::AddTransientBlockFields {
            pos: BlockPos::new(0, 0, 0),
            state_id: generated::blocks::STONE,
        },
    ))?;
    typed(
        p,
        world::AddTransientBlock::decode_body,
        Some(&[0, 0, 0, 0, 0, 0, 0, 0, 1]),
        "actual block-state idMapper VarInt",
    )
}

fn forget_chunk() -> Result<FixtureResult, String> {
    fields(
        play::ForgetLevelChunk {
            chunk_x: -3,
            chunk_z: 7,
        },
        |r| {
            let packed = r.read_i64()?;
            Ok(play::ForgetLevelChunk {
                chunk_x: packed as i32,
                chunk_z: (packed >> 32) as i32,
            })
        },
        Some(&[0, 0, 0, 7, 0xff, 0xff, 0xff, 0xfd]),
        "fixture packed chunk coordinates",
    )
}
fn game_event() -> Result<FixtureResult, String> {
    fields(
        play::GameEvent::start_waiting_for_chunks(),
        |r| {
            let event = r.read_u8()?;
            check(
                event == play::GameEventKind::StartWaitingForLevelChunks as u8,
                "game event fixture",
            )?;
            Ok(play::GameEvent {
                event: play::GameEventKind::StartWaitingForLevelChunks,
                value: r.read_f32()?,
            })
        },
        Some(&[13, 0, 0, 0, 0]),
        "one declared event discriminant",
    )
}
fn game_rules_verified() -> Result<FixtureResult, String> {
    let p = proto(scoreboard::GameRuleValuesS2C::new(vec![(
        proto(Identifier::minecraft("keep_inventory"))?,
        "true".into(),
    )]))?;
    typed(
        p,
        scoreboard::GameRuleValuesS2C::decode_body,
        Some(b"\x01\x18minecraft:keep_inventory\x04true"),
        "verified 26.3 GameRuleValues ResourceKey + string map",
    )
}
fn game_test_highlight_verified() -> Result<FixtureResult, String> {
    let p = debug::GameTestHighlightPos {
        absolute_pos: proto(debug::PackedBlockPosition::new(-2, 64, 3))?,
        relative_pos: proto(debug::PackedBlockPosition::new(1, 0, 1))?,
    };
    typed(
        p,
        |r| exact_reader(r, debug::GameTestHighlightPos::decode_exact),
        None,
        "verified 26.3 GameTestHighlightPos absolute + relative BlockPos",
    )
}
fn mount_screen() -> Result<FixtureResult, String> {
    typed(
        inventory::MountScreenOpen {
            container_id: 130,
            inventory_columns: 5,
            entity_id: 258,
        },
        inventory::MountScreenOpen::decode_body,
        Some(&[0x82, 1, 5, 0, 0, 1, 2]),
        "current inventory codec roundtrip; checked wrapper/native ContainerId ABI not verified",
    )
}
fn hurt_animation() -> Result<FixtureResult, String> {
    typed(
        multiplayer::HurtAnimation {
            entity_id: 130,
            yaw: 90.0,
        },
        multiplayer::HurtAnimation::decode_body,
        Some(&[0x82, 1, 0x42, 0xb4, 0, 0]),
        "local typed decoder",
    )
}
fn initialize_border() -> Result<FixtureResult, String> {
    typed(
        play_ext::InitializeBorder {
            center_x: -2.5,
            center_z: 3.0,
            old_diameter: 20.0,
            new_diameter: 40.0,
            lerp_millis: 130,
            portal_teleport_boundary: 29999984,
            warning_blocks: 5,
            warning_time_seconds: 15,
        },
        |r| exact_reader(r, play_ext::InitializeBorder::decode_payload),
        None,
        "local exact payload decoder",
    )
}
fn keep_alive() -> Result<FixtureResult, String> {
    fields(
        play::PlayKeepAliveS2C {
            id: 0x0102030405060708,
        },
        |r| Ok(play::PlayKeepAliveS2C { id: r.read_i64()? }),
        Some(&[1, 2, 3, 4, 5, 6, 7, 8]),
        "fixed big-endian i64",
    )
}
fn decode_empty_chunk_fixture(r: &mut PacketReader<'_>) -> ProtocolResult<chunk::ChunkPacketData> {
    let x = r.read_i32()?;
    let z = r.read_i32()?;
    check(r.read_varint()? == 0, "fixture heightmap count")?;
    let section_bytes = r.read_prefixed_bytes(256)?;
    let mut section = PacketReader::new(section_bytes);
    check(
        section.read_i16()? == 0 && section.read_i16()? == 0,
        "fixture section counts",
    )?;
    check(
        section.read_u8()? == 0 && section.read_varint()? == generated::blocks::AIR,
        "fixture single block palette",
    )?;
    check(
        section.read_u8()? == 0 && section.read_varint()? == 0,
        "fixture single biome palette",
    )?;
    check(section.is_empty(), "fixture section trailing")?;
    check(r.read_varint()? == 0, "fixture block entity count")?;
    for _ in 0..4 {
        check(r.read_varint()? == 0, "fixture empty light mask")?;
    }
    check(
        r.read_varint()? == 0 && r.read_varint()? == 0,
        "fixture light update counts",
    )?;
    Ok(chunk::ChunkPacketData::empty_void(x, z, 1))
}
fn level_chunk() -> Result<FixtureResult, String> {
    let p = chunk::ChunkPacketData::empty_void(-2, 3, 1);
    let raw = proto(p.to_raw_packet())?;
    let a = raw_fixture(&p, None)?;
    let b = raw_fixture(&raw, None)?;
    if a != b
        || <chunk::ChunkPacketData as ClientboundPacket>::PACKET_ID
            != <play::LevelChunkWithLightRaw as ClientboundPacket>::PACKET_ID
    {
        return Err("structured/raw chunk binding differs".into());
    }
    fields(
        p,
        decode_empty_chunk_fixture,
        None,
        "one all-air section, empty heightmaps/light/BE; structured/raw frame equality; not general chunk decoding",
    )
}
fn level_event() -> Result<FixtureResult, String> {
    typed(
        world::LevelEvent {
            event_type: 2001,
            pos: BlockPos::new(-2, 64, 3),
            data: generated::blocks::AIR,
            global_event: false,
        },
        world::LevelEvent::decode_body,
        None,
        "local typed decoder",
    )
}

fn player_chat_verified() -> Result<FixtureResult, String> {
    let p = screens::ClientboundPlayerChat {
        global_index: 7,
        sender: Uuid::from_u128(2),
        index: 3,
        signature: None,
        signed_body: nested_b::SignedMessageBodyPackedWire {
            content: "x".into(),
            timestamp_millis: 123,
            salt: 9,
            last_seen: vec![nested_b::PackedMessageSignature::Cached(0)],
        },
        unsigned_content: None,
        filter: nested_b::FilterMaskWire::PassThrough,
        chat_type: screens::ChatTypeWire::Reference(0),
        name: proto(items_map::MapNameWire::literal("n"))?,
        target_name: None,
    };
    typed(
        p,
        screens::ClientboundPlayerChat::decode_body,
        None,
        "verified 26.3 PlayerChat literal Component + reference ChatType",
    )
}
fn checked_mount_verified() -> Result<FixtureResult, String> {
    let p = proto(screens::ClientboundMountScreenOpen::new(130, 5, 258))?;
    let mut body = BytesMut::new();
    proto(p.encode_body(&mut body))?;
    let mut r = PacketReader::new(&body);
    let decoded = proto(screens::ClientboundMountScreenOpen::decode_body(&mut r))?;
    if !r.is_empty() || decoded.to_mount_screen_open() != p.to_mount_screen_open() {
        return Err("checked mount screen wrapper roundtrip mismatch".into());
    }
    Ok(FixtureResult {
        coverage: MatrixCoverage::TypedBodyRoundTrip,
        body_bytes: Some(body.len()),
        strict_rejection_exercised: false,
        note: "verified 26.3 ClientboundMountScreenOpen checked wrapper",
    })
}
fn open_book_verified() -> Result<FixtureResult, String> {
    let p = screens::ClientboundOpenBook {
        hand: screens::HandView::OffHand,
    };
    typed(
        p,
        screens::ClientboundOpenBook::decode_body,
        Some(&[1]),
        "verified 26.3 OpenBook InteractionHand VarInt",
    )
}
fn sign_editor_verified() -> Result<FixtureResult, String> {
    let p = screens::ClientboundOpenSignEditor {
        pos: BlockPos::new(0, 0, 0),
        slot: screens::SignSlotView::Front,
    };
    typed(
        p,
        screens::ClientboundOpenSignEditor::decode_body,
        Some(&[0, 0, 0, 0, 0, 0, 0, 0, 1]),
        "verified 26.3 OpenSignEditor BlockPos + SignTextSlot VarInt",
    )
}
fn combat_end() -> Result<FixtureResult, String> {
    typed(
        combat::PlayerCombatEndS2C { duration: 130 },
        combat::PlayerCombatEndS2C::decode,
        Some(&[0x82, 1]),
        "local typed decoder",
    )
}
fn combat_enter() -> Result<FixtureResult, String> {
    typed(
        combat::PlayerCombatEnterS2C,
        combat::PlayerCombatEnterS2C::decode,
        Some(&[]),
        "unit packet",
    )
}
fn combat_kill() -> Result<FixtureResult, String> {
    typed(
        combat::PlayerCombatKillS2C {
            player_id: 130,
            message: proto(combat::TrustedComponentWire::literal("matrix"))?,
        },
        combat::PlayerCombatKillS2C::decode,
        Some(b"\x82\x01\x08\x00\x06matrix"),
        "literal component only; game presentation",
    )
}
fn remove_effect() -> Result<FixtureResult, String> {
    typed(
        combat::RemoveMobEffectS2C {
            entity_id: 130,
            effect_id: 3,
        },
        combat::RemoveMobEffectS2C::decode,
        Some(&[0x82, 1, 3]),
        "local numeric holder codec",
    )
}
fn update_effect_verified() -> Result<FixtureResult, String> {
    let p = combat::UpdateMobEffectS2C {
        entity_id: 130,
        effect_id: 1,
        effect_amplifier: 2,
        effect_duration_ticks: -1,
        tail: combat::EffectTail::new(combat::EffectFlags {
            ambient: false,
            visible: true,
            show_icon: true,
            blend: false,
        }),
    };
    typed(
        p,
        combat::UpdateMobEffectS2C::decode,
        Some(&[0x82, 1, 1, 2, 0xff, 0xff, 0xff, 0xff, 0x0f, 0x06]),
        "verified 26.3 UpdateMobEffect MobEffect holder(0..40) + 1-byte flags",
    )
}
fn swing_animation() -> Result<FixtureResult, String> {
    typed(
        combat::SwingAnimationS2C {
            entity_id: 130,
            hand: combat::SwingHand::Off,
            animation: combat::SwingKind::Stab,
            duration_ticks: 5,
        },
        combat::SwingAnimationS2C::decode,
        Some(&[0x82, 1, 1, 2, 5]),
        "local virtual animation codec",
    )
}
fn take_item() -> Result<FixtureResult, String> {
    typed(
        combat::TakeItemEntityS2C {
            item_id: 130,
            player_id: 7,
            amount: 2,
        },
        combat::TakeItemEntityS2C::decode,
        Some(&[0x82, 1, 7, 2]),
        "local packet, no inventory mutation",
    )
}
fn store_cookie_verified() -> Result<FixtureResult, String> {
    let p = links::ClientboundStoreCookie {
        key: proto(Identifier::new("test", "cookie"))?,
        payload: proto(links::CookiePayload::new_checked(&[0x12, 0x34]))?,
    };
    typed(
        p,
        links::ClientboundStoreCookie::decode_body,
        None,
        "verified 26.3 StoreCookie key + 5120-capped payload",
    )
}
fn ping() -> Result<FixtureResult, String> {
    typed(
        links::ClientboundPing { id: 0x12345678 },
        links::ClientboundPing::decode_body,
        Some(&[0x12, 0x34, 0x56, 0x78]),
        "fixed i32",
    )
}
fn pong() -> Result<FixtureResult, String> {
    typed(
        links::ClientboundPongResponse {
            time: 0x0102030405060708,
        },
        links::ClientboundPongResponse::decode_body,
        Some(&[1, 2, 3, 4, 5, 6, 7, 8]),
        "fixed i64",
    )
}
fn start_configuration() -> Result<FixtureResult, String> {
    typed(
        links::ClientboundStartConfiguration,
        links::ClientboundStartConfiguration::decode_body,
        Some(&[]),
        "unit packet; no phase transition executed",
    )
}
fn low_disk_warning() -> Result<FixtureResult, String> {
    typed(
        links::ClientboundLowDiskSpaceWarning,
        links::ClientboundLowDiskSpaceWarning::decode_body,
        Some(&[]),
        "unit packet",
    )
}
fn server_data_verified() -> Result<FixtureResult, String> {
    let p = links::ClientboundServerData {
        motd: proto(items_map::MapNameWire::literal("matrix"))?,
        icon_bytes: Some(vec![1, 2]),
    };
    typed(
        p,
        links::ClientboundServerData::decode_body,
        Some(b"\x08\x00\x06matrix\x01\x02\x01\x02"),
        "verified 26.3 ServerData literal MOTD + optional icon bytes",
    )
}
fn server_links_verified() -> Result<FixtureResult, String> {
    let p = links::ClientboundServerLinks {
        links: vec![
            links::ServerLinkWire {
                label: links::ServerLinkLabel::Known(links::KnownLinkType::Website),
                link: "https://example.invalid".into(),
            },
            links::ServerLinkWire {
                label: links::ServerLinkLabel::CustomLiteral(proto(
                    items_map::MapNameWire::literal("Docs"),
                )?),
                link: "https://example.invalid/docs".into(),
            },
        ],
    };
    typed(
        p,
        links::ClientboundServerLinks::decode_body,
        None,
        "verified 26.3 ServerLinks KnownLinkType + literal Component",
    )
}
fn report_details() -> Result<FixtureResult, String> {
    typed(
        links::ClientboundCustomReportDetails {
            details: vec![("fixture".into(), "example".into())],
        },
        links::ClientboundCustomReportDetails::decode_body,
        Some(b"\x01\x07fixture\x07example"),
        "synthetic map; no diagnostic data or secrets",
    )
}
fn post_effects() -> Result<FixtureResult, String> {
    typed(
        links::ClientboundPostEffects {
            effects: vec![proto(Identifier::new("test", "matrix"))?],
        },
        links::ClientboundPostEffects::decode_body,
        Some(b"\x01\x0btest:matrix"),
        "local identifier list",
    )
}
fn test_instance_verified() -> Result<FixtureResult, String> {
    let p = debug::TestInstanceBlockStatus {
        status: proto(items_map::MapNameWire::literal("ok"))?,
        size: Some([1, -2, 300]),
    };
    typed(
        p,
        |r| {
            exact_reader(
                r,
                debug::TestInstanceBlockStatus::<items_map::MapNameWire, [i32; 3]>::decode_exact,
            )
        },
        Some(&[
            8, 0, 2, b'o', b'k', 1, 1, 0xfe, 0xff, 0xff, 0xff, 0x0f, 0xac, 2,
        ]),
        "verified 26.3 TestInstanceBlockStatus literal Component + optional Vec3i",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_group_a_compiled_ids_and_report_order() {
        assert_eq!(verify_play_s2c_group_a().unwrap(), 48);
        assert_eq!(PLAY_S2C_GROUP_A.len(), 48);
        for (id, d) in PLAY_S2C_GROUP_A.iter().enumerate() {
            assert_eq!(d.id, id as i32);
            assert_eq!(
                generated::packet_name(ProtocolState::Play, PacketDirection::Clientbound, d.id),
                Some(d.name)
            );
        }
    }

    #[test]
    fn all_group_a_rows_have_real_fixture_or_explicit_gap() {
        let report = play_s2c_group_a_matrix_report().unwrap();
        assert_eq!(report.rows.len(), 48);
        let failures: Vec<_> = report
            .rows
            .iter()
            .filter(|r| r.coverage == MatrixCoverage::Failed)
            .collect();
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(report.successful(), 48);
        assert_eq!(report.blocked(), 0);
        assert!(report.rows.iter().all(|r| r.body_bytes.is_some()));
    }

    #[test]
    fn strict_group_a_encode_matrix_covers_all_48_packets() {
        assert_eq!(run_play_s2c_group_a_encode_matrix().unwrap(), 48);
    }

    #[test]
    fn all_four_named_modules_have_packet_type_coverage() {
        assert_eq!(verify_named_module_catalog().unwrap(), 34);
        let report = named_module_matrix_report().unwrap();
        let failures: Vec<_> = report
            .rows
            .iter()
            .filter(|r| r.coverage == MatrixCoverage::Failed)
            .collect();
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(report.rows.len(), 34);
        assert_eq!(report.successful(), 34);
        assert_eq!(report.blocked(), 0);
        let prefixes: Vec<_> = ["screens::", "combat::", "links::", "debug::"]
            .into_iter()
            .map(|prefix| {
                report
                    .rows
                    .iter()
                    .filter(|r| r.descriptor.type_name.starts_with(prefix))
                    .count()
            })
            .collect();
        assert_eq!(prefixes, vec![6, 10, 11, 7]);
        assert!(
            report
                .rows
                .iter()
                .all(|r| r.coverage == MatrixCoverage::TypedBodyRoundTrip)
        );
    }

    #[test]
    fn duplicate_entity_and_chunk_bindings_compared() {
        assert_eq!(
            entity_event().unwrap().coverage,
            MatrixCoverage::TypedBodyRoundTrip
        );
        assert_eq!(
            level_chunk().unwrap().coverage,
            MatrixCoverage::FixtureFieldRoundTrip
        );
        assert_eq!(
            multiplayer::EntityEvent::PACKET_ID,
            <vanilla_play::EntityEventS2C as ClientboundPacket>::PACKET_ID
        );
        assert_eq!(
            chunk::ChunkPacketData::PACKET_ID,
            play::LevelChunkWithLightRaw::PACKET_ID
        );
    }
}
