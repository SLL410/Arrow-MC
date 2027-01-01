#![forbid(unsafe_code)]
//! Play clientbound Group C (protocol 777), an executable Rust codec catalogue.
//!
//! ID/key evidence: docs/PROTOCOL_26_3_VERIFY_REPORT.json, run
//! 1e4dccfedab5161982c23c07, SHA256
//! b5f5d616fb344043107ed4adf243b046a9250d467083587f167c9bd799d2f008.
//! Every source row is PARTIAL in that report. The current build fallback
//! table also agrees with all group keys/IDs. Compiled constants are checked
//! against the report ordering and generated lookup, not copied numeric IDs.
//! This matrix checks actual Rust packet bodies. It is NOT a Java bytecode
//! comparison, a dispatch audit, a native client observation or release gate.
//! Missing verified nested bindings are explicit blocked rows, not fixtures.

use crate::generated;
use crate::nbt::NbtTag;
use crate::packets::{
    ClientboundPacket, dialog, display, hud_audio, inventory, multiplayer, play, play_ext,
    play_s2c_combat_effects, play_s2c_common_links, play_s2c_debug_test, play_s2c_entities_motion,
    play_s2c_items_trade_map, play_s2c_recipes_tags, play_s2c_scoreboard_border,
    play_s2c_world_blocks, vanilla_play,
};
use crate::state::{PacketDirection, ProtocolState};
use crate::types::{BlockPos, Identifier, PacketReader, ProtocolError, ProtocolResult};
use bytes::BytesMut;
use glam::DVec3;
use std::collections::{BTreeMap, BTreeSet};

pub const GROUP_C_FIRST: i32 = 96;
pub const GROUP_C_LAST: i32 = 143;
pub const GROUP_C_COUNT: usize = 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayS2CDescriptorC {
    pub id: i32,
    pub name: &'static str,
    pub type_name: &'static str,
}

macro_rules! catalogue {
    ($($ty:path => $name:literal,)+) => {
        pub const PLAY_S2C_GROUP_C: [PlayS2CDescriptorC; GROUP_C_COUNT] = [
            $(PlayS2CDescriptorC {
                id: <$ty as ClientboundPacket>::PACKET_ID,
                name: $name,
                type_name: stringify!($ty),
            },)+
        ];
        const PACKET_STATES: [ProtocolState; GROUP_C_COUNT] = [
            $(<$ty as ClientboundPacket>::STATE,)+
        ];
    };
}

catalogue! {
    play::SetChunkCacheCenter => "minecraft:set_chunk_cache_center",
    play_s2c_world_blocks::SetChunkCacheRadius => "minecraft:set_chunk_cache_radius",
    play_s2c_items_trade_map::SetCursorItemS2C => "minecraft:set_cursor_item",
    play_s2c_world_blocks::SetDefaultSpawnPosition => "minecraft:set_default_spawn_position",
    play_s2c_scoreboard_border::SetDisplayObjectiveS2C => "minecraft:set_display_objective",
    display::SetEntityDataTyped => "minecraft:set_entity_data",
    play_s2c_entities_motion::SetEntityLink => "minecraft:set_entity_link",
    multiplayer::SetEntityMotion => "minecraft:set_entity_motion",
    inventory::SetEquipment => "minecraft:set_equipment",
    vanilla_play::SetExperienceS2C => "minecraft:set_experience",
    multiplayer::SetHealth => "minecraft:set_health",
    inventory::SetHeldSlot => "minecraft:set_held_slot",
    play_s2c_scoreboard_border::SetObjectiveS2C => "minecraft:set_objective",
    display::SetPassengers => "minecraft:set_passengers",
    play_s2c_items_trade_map::SetPlayerInventoryS2C => "minecraft:set_player_inventory",
    play_ext::SetPlayerTeam => "minecraft:set_player_team",
    play_s2c_scoreboard_border::SetScoreS2C => "minecraft:set_score",
    play_s2c_world_blocks::SetSimulationDistance => "minecraft:set_simulation_distance",
    play::SetSubtitleText => "minecraft:set_subtitle_text",
    play::SetTime => "minecraft:set_time",
    play::SetTitleText => "minecraft:set_title_text",
    play::SetTitlesAnimation => "minecraft:set_titles_animation",
    hud_audio::SoundEntity => "minecraft:sound_entity",
    hud_audio::Sound => "minecraft:sound",
    play_s2c_common_links::ClientboundStartConfiguration => "minecraft:start_configuration",
    hud_audio::StopSound => "minecraft:stop_sound",
    play_s2c_common_links::ClientboundStoreCookie => "minecraft:store_cookie",
    play_s2c_combat_effects::SwingAnimationS2C => "minecraft:swing_animation",
    play::SystemChat => "minecraft:system_chat",
    play_ext::TabList => "minecraft:tab_list",
    play_s2c_recipes_tags::TagQueryS2C => "minecraft:tag_query",
    play_s2c_combat_effects::TakeItemEntityS2C => "minecraft:take_item_entity",
    display::TeleportEntity => "minecraft:teleport_entity",
    play_s2c_debug_test::TestInstanceBlockStatus => "minecraft:test_instance_block_status",
    play::TickingState => "minecraft:ticking_state",
    play_s2c_scoreboard_border::TickingStepS2C => "minecraft:ticking_step",
    play_ext::Transfer => "minecraft:transfer",
    play_ext::UpdateAdvancements => "minecraft:update_advancements",
    multiplayer::UpdateAttributes => "minecraft:update_attributes",
    play_s2c_combat_effects::UpdateMobEffectS2C => "minecraft:update_mob_effect",
    play_s2c_recipes_tags::UpdateRecipesS2C => "minecraft:update_recipes",
    play_s2c_recipes_tags::UpdateTagsS2C => "minecraft:update_tags",
    play_s2c_entities_motion::ProjectilePower => "minecraft:projectile_power",
    play_s2c_common_links::ClientboundCustomReportDetails => "minecraft:custom_report_details",
    play_s2c_common_links::ClientboundServerLinks => "minecraft:server_links",
    play_s2c_entities_motion::Waypoint => "minecraft:waypoint",
    dialog::ClearDialog => "minecraft:clear_dialog",
    dialog::ShowDialog => "minecraft:show_dialog",
}

/// Verify actual compiled trait constants, phase and both generated lookup
/// directions against the pinned report sequence. A duplicate key/ID or
/// missing lookup is an error even if the array happens to have length 48.
pub fn verify_play_s2c_group_c() -> Result<usize, String> {
    let mut ids = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut types = BTreeSet::new();
    for ((expected, descriptor), state) in (GROUP_C_FIRST..=GROUP_C_LAST)
        .zip(PLAY_S2C_GROUP_C.iter())
        .zip(PACKET_STATES)
    {
        if state != ProtocolState::Play || descriptor.id != expected {
            return Err(format!(
                "{}: expected Play ID {expected}, got {state:?}/{}",
                descriptor.name, descriptor.id
            ));
        }
        if !ids.insert(descriptor.id)
            || !names.insert(descriptor.name)
            || !types.insert(descriptor.type_name)
        {
            return Err(format!("duplicate descriptor {descriptor:?}"));
        }
        if generated::packet_id(state, PacketDirection::Clientbound, descriptor.name)
            != Some(descriptor.id)
            || generated::packet_name(state, PacketDirection::Clientbound, descriptor.id)
                != Some(descriptor.name)
        {
            return Err(format!("generated lookup differs for {descriptor:?}"));
        }
    }
    if ids.len() != GROUP_C_COUNT {
        return Err(format!("expected {GROUP_C_COUNT} IDs, got {}", ids.len()));
    }
    Ok(ids.len())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleCoverage {
    /// Existing concrete packet decoder and encoder; fixture exact re-encode.
    TypedRoundTrip,
    /// Existing decoder and encoder, but only a documented subset of branches.
    RestrictedTypedRoundTrip,
    /// Catalogue-local field reader using existing PacketReader/NBT primitives.
    /// No pre-existing complete packet decoder and no independent Java oracle.
    ReaderWitness,
    /// Real packet wrapper encoder with actual pre-baked metadata bytes.
    /// Only the outer prefix and preserved body are checked.
    RawWrapper,
    /// No production constructor/verified nested codec in inspected sources.
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatrixEntry {
    pub descriptor: PlayS2CDescriptorC,
    pub coverage: SampleCoverage,
    pub samples: usize,
    pub encoded_bytes: usize,
    pub gap: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayS2CGroupCMatrix {
    /// Exactly one row per report ID, including blocked rows.
    pub entries: Vec<MatrixEntry>,
    pub packets_report_loaded: bool,
    pub all_official_reports_loaded: bool,
}

impl PlayS2CGroupCMatrix {
    pub fn count(&self, coverage: SampleCoverage) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.coverage == coverage)
            .count()
    }
    pub fn encoded_packets(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.samples != 0)
            .count()
    }
    pub fn typed_roundtrip_packets(&self) -> usize {
        self.count(SampleCoverage::TypedRoundTrip)
            + self.count(SampleCoverage::RestrictedTypedRoundTrip)
    }
    pub fn sample_count(&self) -> usize {
        self.entries.iter().map(|entry| entry.samples).sum()
    }
}

fn packet_error<T: ClientboundPacket>(label: &str, error: impl std::fmt::Display) -> String {
    format!("Play clientbound {} {label}: {error}", T::PACKET_ID)
}
fn encode_packet<T: ClientboundPacket>(packet: &T) -> Result<BytesMut, String> {
    let mut body = BytesMut::new();
    ClientboundPacket::encode(packet, &mut body)
        .map_err(|error| packet_error::<T>("encode", error))?;
    Ok(body)
}

struct MatrixBuilder {
    rows: BTreeMap<i32, MatrixEntry>,
}
impl MatrixBuilder {
    fn new() -> Self {
        Self {
            rows: BTreeMap::new(),
        }
    }
    fn record<T: ClientboundPacket>(
        &mut self,
        coverage: SampleCoverage,
        bytes: Option<usize>,
        gap: Option<&'static str>,
    ) -> Result<(), String> {
        if T::STATE != ProtocolState::Play
            || (coverage == SampleCoverage::Blocked) != bytes.is_none()
        {
            return Err(packet_error::<T>("matrix", "phase/coverage mismatch"));
        }
        let descriptor = PLAY_S2C_GROUP_C
            .iter()
            .find(|descriptor| descriptor.id == T::PACKET_ID)
            .copied()
            .ok_or_else(|| packet_error::<T>("matrix", "ID outside catalogue"))?;
        let entry = self.rows.entry(descriptor.id).or_insert(MatrixEntry {
            descriptor,
            coverage,
            samples: 0,
            encoded_bytes: 0,
            gap,
        });
        if entry.coverage != coverage || entry.gap != gap {
            return Err(packet_error::<T>("matrix", "contradictory case coverage"));
        }
        if let Some(len) = bytes {
            entry.samples = entry
                .samples
                .checked_add(1)
                .ok_or_else(|| packet_error::<T>("matrix", "sample overflow"))?;
            entry.encoded_bytes = entry
                .encoded_bytes
                .checked_add(len)
                .ok_or_else(|| packet_error::<T>("matrix", "byte overflow"))?;
        }
        Ok(())
    }

    fn roundtrip_with<T: ClientboundPacket>(
        &mut self,
        packet: T,
        coverage: SampleCoverage,
        gap: Option<&'static str>,
        decode: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<T>,
        same: impl FnOnce(&T, &T) -> bool,
    ) -> Result<(), String> {
        let body = encode_packet(&packet)?;
        let mut reader = PacketReader::new(&body);
        let decoded = decode(&mut reader).map_err(|error| packet_error::<T>("decode", error))?;
        if !reader.is_empty() {
            return Err(packet_error::<T>(
                "decode",
                format!("{} trailing bytes", reader.remaining()),
            ));
        }
        if !same(&packet, &decoded) {
            return Err(packet_error::<T>("roundtrip", "semantic fixture mismatch"));
        }
        if encode_packet(&decoded)? != body {
            return Err(packet_error::<T>("roundtrip", "re-encoded body differs"));
        }
        self.record::<T>(coverage, Some(body.len()), gap)
    }
    fn typed<T: ClientboundPacket + PartialEq>(
        &mut self,
        packet: T,
        decode: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<T>,
    ) -> Result<(), String> {
        self.roundtrip_with(
            packet,
            SampleCoverage::TypedRoundTrip,
            None,
            decode,
            |a, b| a == b,
        )
    }
    fn restricted<T: ClientboundPacket + PartialEq>(
        &mut self,
        packet: T,
        gap: &'static str,
        decode: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<T>,
    ) -> Result<(), String> {
        self.roundtrip_with(
            packet,
            SampleCoverage::RestrictedTypedRoundTrip,
            Some(gap),
            decode,
            |a, b| a == b,
        )
    }
    fn reader_witness<T: ClientboundPacket + PartialEq>(
        &mut self,
        packet: T,
        decode: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<T>,
    ) -> Result<(), String> {
        self.roundtrip_with(
            packet,
            SampleCoverage::ReaderWitness,
            Some("catalogue field reader, not an existing complete packet decoder"),
            decode,
            |a, b| a == b,
        )
    }
    fn finish(self) -> Result<PlayS2CGroupCMatrix, String> {
        if self.rows.len() != GROUP_C_COUNT
            || PLAY_S2C_GROUP_C
                .iter()
                .any(|row| !self.rows.contains_key(&row.id))
        {
            return Err(format!(
                "matrix omitted descriptor: {} of {GROUP_C_COUNT} rows",
                self.rows.len()
            ));
        }
        Ok(PlayS2CGroupCMatrix {
            entries: self.rows.into_values().collect(),
            packets_report_loaded: generated::REPORTS_PACKETS_LOADED,
            all_official_reports_loaded: generated::FROM_OFFICIAL_REPORTS,
        })
    }
}

fn bad(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn count(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<usize> {
    let value = r.read_varint()?;
    let n = usize::try_from(value).map_err(|_| ProtocolError::NegativeLength(value))?;
    if n > max {
        return Err(ProtocolError::LengthExceedsLimit { len: n, max });
    }
    Ok(n)
}

/// Adapt an existing decode_payload that itself checks exact full consumption.
/// Advance the reader only AFTER that exact decoder has succeeded.
fn exact_slice<T>(
    reader: &mut PacketReader<'_>,
    decode: impl FnOnce(&[u8]) -> ProtocolResult<T>,
) -> ProtocolResult<T> {
    let n = reader.remaining();
    let value = decode(reader.remaining_slice())?;
    reader.read_bytes(n)?;
    Ok(value)
}

fn read_chunk_center(r: &mut PacketReader<'_>) -> ProtocolResult<play::SetChunkCacheCenter> {
    Ok(play::SetChunkCacheCenter {
        chunk_x: r.read_varint()?,
        chunk_z: r.read_varint()?,
    })
}
fn read_passengers(r: &mut PacketReader<'_>) -> ProtocolResult<display::SetPassengers> {
    let vehicle_entity_id = r.read_varint()?;
    let n = count(r, 4096)?;
    let mut passenger_ids = Vec::with_capacity(n);
    for _ in 0..n {
        passenger_ids.push(r.read_varint()?);
    }
    Ok(display::SetPassengers {
        vehicle_entity_id,
        passenger_ids,
    })
}
fn read_time(r: &mut PacketReader<'_>) -> ProtocolResult<play::SetTime> {
    let world_age = r.read_i64()?;
    let n = count(r, 64)?;
    let mut seen = BTreeSet::new();
    let mut clock_updates = Vec::with_capacity(n);
    for _ in 0..n {
        let id = r.read_varint()?;
        if id < 0 || !seen.insert(id) {
            return Err(bad("clock fixture ID", id));
        }
        let total_ticks = r.read_varlong()?;
        let partial_tick = r.read_f32()?;
        let rate = r.read_f32()?;
        if !partial_tick.is_finite() || !rate.is_finite() {
            return Err(bad("clock fixture float", id));
        }
        clock_updates.push((
            id,
            play::ClockNetworkState {
                total_ticks,
                partial_tick,
                rate,
            },
        ));
    }
    Ok(play::SetTime {
        world_age,
        clock_updates,
    })
}
fn read_teleport(r: &mut PacketReader<'_>) -> ProtocolResult<display::TeleportEntity> {
    let entity_id = r.read_varint()?;
    let position = r.read_dvec3()?;
    let delta_movement = r.read_dvec3()?;
    let yaw = r.read_f32()?;
    let pitch = r.read_f32()?;
    let bits = r.read_i32()?;
    let flags =
        play::PlayerPositionFlags::from_bits(bits).ok_or_else(|| bad("position flags", bits))?;
    let on_ground = r.read_bool()?;
    Ok(display::TeleportEntity {
        entity_id,
        position,
        delta_movement,
        yaw,
        pitch,
        flags,
        on_ground,
    })
}
fn text(s: &str) -> NbtTag {
    NbtTag::String(s.to_owned())
}

const STACK_GAP: &str =
    "empty/plain optional stack; nonempty component-aware registry branches not exercised";
const EQUIPMENT_GAP: &str = "known local slots/continuation and empty/plain stack only; full slot/component authority not verified";
const TEAM_GAP: &str =
    "existing team action codec; text and registry semantics not independently observed";
const ADVANCEMENT_GAP: &str =
    "existing positioned advancement and plain icon; full nested component registry not exercised";
const DIALOG_GAP: &str =
    "inline and registry-holder syntax; live dialog registry/client authorization not verified";

fn group_c_96_to_111(matrix: &mut MatrixBuilder) -> Result<(), String> {
    use play_s2c_items_trade_map::{SetCursorItemS2C, SetPlayerInventoryS2C, StackWire};
    use play_s2c_scoreboard_border::{ObjectiveChange, SetDisplayObjectiveS2C, SetObjectiveS2C};
    use play_s2c_world_blocks::{RespawnData, SetChunkCacheRadius, SetDefaultSpawnPosition};
    matrix.reader_witness(
        play::SetChunkCacheCenter {
            chunk_x: -5,
            chunk_z: 300,
        },
        read_chunk_center,
    )?;
    matrix.typed(
        SetChunkCacheRadius { radius: 300 },
        SetChunkCacheRadius::decode_body,
    )?;
    matrix.restricted(
        SetCursorItemS2C {
            contents: StackWire::empty_optional(),
        },
        STACK_GAP,
        SetCursorItemS2C::decode,
    )?;
    let stack = StackWire::plain_optional(1, 3)
        .map_err(|e| packet_error::<SetCursorItemS2C>("plain stack", e))?;
    matrix.restricted(
        SetCursorItemS2C { contents: stack },
        STACK_GAP,
        SetCursorItemS2C::decode,
    )?;
    let spawn = SetDefaultSpawnPosition::prepare(RespawnData {
        dimension: Identifier::minecraft("overworld")
            .map_err(|e| packet_error::<SetDefaultSpawnPosition>("dim", e))?,
        pos: BlockPos::new(0, 64, 0),
        yaw: 90.0,
        pitch: 0.0,
    })
    .map_err(|e| packet_error::<SetDefaultSpawnPosition>("prepare", e))?;
    matrix.typed(spawn, SetDefaultSpawnPosition::decode_body)?;
    matrix.typed(
        SetDisplayObjectiveS2C {
            slot: 1,
            objective_name: "score".into(),
        },
        SetDisplayObjectiveS2C::decode_body,
    )?;

    matrix.restricted(display::SetEntityDataTyped{entity_id:301,entries:vec![
        display::EntityDataEntry{index:0,value:display::EntityDataValue::Byte(0x20)},
        display::EntityDataEntry{index:1,value:display::EntityDataValue::Int(300)},
    ]},"registry-bound holders require explicit snapshot; rich Components and incomplete nested DCP are fail-closed",
        display::SetEntityDataTyped::decode_body)?;

    matrix.typed(
        play_s2c_entities_motion::SetEntityLink {
            source_id: 123,
            dest_id: 456,
        },
        play_s2c_entities_motion::SetEntityLink::decode_body,
    )?;
    matrix.typed(
        multiplayer::SetEntityMotion {
            entity_id: 301,
            motion: DVec3::ZERO,
        },
        multiplayer::SetEntityMotion::decode_body,
    )?;
    matrix.restricted(
        inventory::SetEquipment {
            entity_id: 11,
            equipment: vec![
                inventory::EquipmentEntry {
                    slot: 0,
                    item: inventory::ItemStack::Empty,
                },
                inventory::EquipmentEntry {
                    slot: 2,
                    item: inventory::ItemStack::Present {
                        count: 1,
                        item_id: 1,
                        patch: inventory::DataComponentPatch {
                            added: vec![],
                            removed: vec![],
                        },
                    },
                },
            ],
        },
        EQUIPMENT_GAP,
        inventory::SetEquipment::decode_body,
    )?;
    matrix.typed(
        vanilla_play::SetExperienceS2C {
            experience_progress: 0.5,
            experience_level: 12,
            total_experience: 301,
        },
        vanilla_play::SetExperienceS2C::decode_body,
    )?;

    // Report lists two real trait implementations at the same ID. The
    // catalogue picks multiplayer::SetHealth; verify the second codec too,
    // without adding another descriptor or pretending there is no alias.
    let primary = multiplayer::SetHealth {
        health: 13.5,
        food: 19,
        saturation: 2.0,
    };
    let alternate = vanilla_play::SetHealthS2C {
        health: 13.5,
        food: 19,
        saturation: 2.0,
    };
    let body = encode_packet(&primary)?;
    if <vanilla_play::SetHealthS2C as ClientboundPacket>::PACKET_ID
        != <multiplayer::SetHealth as ClientboundPacket>::PACKET_ID
        || encode_packet(&alternate)? != body
    {
        return Err(packet_error::<multiplayer::SetHealth>(
            "duplicate binding",
            "alternate wire mismatch",
        ));
    }
    let mut r = PacketReader::new(&body);
    let decoded = vanilla_play::SetHealthS2C::decode_body(&mut r)
        .map_err(|e| packet_error::<vanilla_play::SetHealthS2C>("alternate decode", e))?;
    if !r.is_empty() || decoded != alternate {
        return Err(packet_error::<vanilla_play::SetHealthS2C>(
            "alternate",
            "roundtrip mismatch",
        ));
    }
    matrix.typed(primary, multiplayer::SetHealth::decode_body)?;
    matrix.typed(
        inventory::SetHeldSlot { slot: 7 },
        inventory::SetHeldSlot::decode_body,
    )?;
    matrix.restricted(
        SetObjectiveS2C {
            objective_name: "score".into(),
            change: ObjectiveChange::Remove,
        },
        "remove branch; add/update require trusted component and number-format authority",
        SetObjectiveS2C::decode_body,
    )?;
    matrix.reader_witness(
        display::SetPassengers {
            vehicle_entity_id: 12,
            passenger_ids: vec![13, 300],
        },
        read_passengers,
    )?;
    matrix.restricted(
        SetPlayerInventoryS2C {
            slot: 3,
            contents: StackWire::empty_optional(),
        },
        STACK_GAP,
        SetPlayerInventoryS2C::decode,
    )?;
    let stack = StackWire::plain_optional(1, 4)
        .map_err(|e| packet_error::<SetPlayerInventoryS2C>("plain stack", e))?;
    matrix.restricted(
        SetPlayerInventoryS2C {
            slot: 9,
            contents: stack,
        },
        STACK_GAP,
        SetPlayerInventoryS2C::decode,
    )?;

    let info = play_ext::TeamInfo {
        display_name: text("Team"),
        prefix: text("["),
        suffix: text("]"),
        nametag_visibility: play_ext::NameTagVisibility::Always,
        collision_rule: play_ext::CollisionRule::Never,
        color: Some(play_ext::TeamColor::Blue),
        friendly_fire: true,
        can_see_friendly_invisibles: false,
    };
    for action in [
        play_ext::TeamAction::Create {
            info: info.clone(),
            entities: vec!["player".into()],
        },
        play_ext::TeamAction::Remove,
        play_ext::TeamAction::UpdateInfo(info),
        play_ext::TeamAction::AddEntities(vec!["player".into()]),
        play_ext::TeamAction::RemoveEntities(vec!["player".into()]),
    ] {
        matrix.restricted(
            play_ext::SetPlayerTeam {
                name: "team".into(),
                action,
            },
            TEAM_GAP,
            |r| {
                exact_slice(r, |body| {
                    play_ext::SetPlayerTeam::decode_payload(&play_ext::ArrowWire26_3, body)
                })
            },
        )?;
    }
    Ok(())
}

fn group_c_112_to_127(matrix: &mut MatrixBuilder) -> Result<(), String> {
    use hud_audio::{
        DirectSoundEvent, Sound, SoundEntity, SoundEventHolder, SoundSource, StopSound,
    };
    use play_s2c_combat_effects::{SwingAnimationS2C, SwingHand, SwingKind, TakeItemEntityS2C};
    use play_s2c_common_links::{
        ClientboundStartConfiguration, ClientboundStoreCookie, CookiePayload,
    };
    use play_s2c_recipes_tags::{AnonymousCompound, TagQueryS2C};
    use play_s2c_scoreboard_border::SetScoreS2C;
    use play_s2c_world_blocks::SetSimulationDistance;
    matrix.restricted(
        SetScoreS2C {
            owner: "player".into(),
            objective_name: "score".into(),
            score: -5,
            display: None,
            number_format: None,
        },
        "optional display/number-format absent; present branches need verified authority",
        SetScoreS2C::decode_body,
    )?;
    matrix.typed(
        SetSimulationDistance {
            simulation_distance: 12,
        },
        SetSimulationDistance::decode_body,
    )?;
    matrix.reader_witness(
        play::SetSubtitleText {
            text: text("Subtitle"),
        },
        |r| {
            Ok(play::SetSubtitleText {
                text: NbtTag::decode_network(r)?,
            })
        },
    )?;
    matrix.reader_witness(play::SetTime::overworld(12345, 24001, true), read_time)?;
    matrix.reader_witness(
        play::SetTitleText {
            text: text("Title"),
        },
        |r| {
            Ok(play::SetTitleText {
                text: NbtTag::decode_network(r)?,
            })
        },
    )?;
    matrix.reader_witness(
        play::SetTitlesAnimation {
            fade_in: 5,
            stay: 40,
            fade_out: 7,
        },
        |r| {
            Ok(play::SetTitlesAnimation {
                fade_in: r.read_i32()?,
                stay: r.read_i32()?,
                fade_out: r.read_i32()?,
            })
        },
    )?;

    let direct = SoundEventHolder::Direct(DirectSoundEvent {
        location: "test:signal".into(),
        fixed_range: Some(8.0),
    });
    let reference = SoundEventHolder::Registry(1);
    for event in [direct.clone(), reference.clone()] {
        matrix.typed(
            SoundEntity {
                event,
                source: SoundSource::Blocks,
                entity_id: 23,
                volume: 0.75,
                pitch: 1.0,
                seed: 41,
            },
            SoundEntity::decode_body,
        )?;
    }
    for event in [direct, reference] {
        matrix.typed(
            Sound {
                event,
                source: SoundSource::Players,
                position_eighths: [-16, 512, 8],
                volume: 0.5,
                pitch: 1.25,
                seed: 42,
            },
            Sound::decode_body,
        )?;
    }
    matrix.typed(
        ClientboundStartConfiguration,
        ClientboundStartConfiguration::decode_body,
    )?;
    for source in [None, Some(SoundSource::Blocks)] {
        for sound in [None, Some("test:signal".to_owned())] {
            matrix.typed(StopSound { source, sound }, StopSound::decode_body)?;
        }
    }
    let cookie = ClientboundStoreCookie {
        key: Identifier::parse("test:cookie")
            .map_err(|e| packet_error::<ClientboundStoreCookie>("key", e))?,
        payload: CookiePayload::new_checked(&[0x12, 0x34])
            .map_err(|e| packet_error::<ClientboundStoreCookie>("payload", e))?,
    };
    matrix.roundtrip_with(
        cookie,
        SampleCoverage::TypedRoundTrip,
        None,
        ClientboundStoreCookie::decode_body,
        |a, b| a.key.as_str() == b.key.as_str() && a.payload.value() == b.payload.value(),
    )?;
    matrix.typed(
        SwingAnimationS2C {
            entity_id: 21,
            hand: SwingHand::Off,
            animation: SwingKind::Whack,
            duration_ticks: 9,
        },
        SwingAnimationS2C::decode,
    )?;
    matrix.reader_witness(
        play::SystemChat {
            content: text("Example"),
            overlay: true,
        },
        |r| {
            Ok(play::SystemChat {
                content: NbtTag::decode_network(r)?,
                overlay: r.read_bool()?,
            })
        },
    )?;
    matrix.typed(
        play_ext::TabList {
            header: text("Header"),
            footer: text("Footer"),
        },
        |r| {
            exact_slice(r, |body| {
                play_ext::TabList::decode_payload(&play_ext::ArrowWire26_3, body)
            })
        },
    )?;

    let tag = AnonymousCompound::new_checked(&[10, 3, 0, 1, b'x', 0, 0, 0, 42, 0])
        .map_err(|e| packet_error::<TagQueryS2C>("NBT fixture", e))?;
    for tag in [None, Some(tag)] {
        matrix.roundtrip_with(
            TagQueryS2C {
                transaction_id: 301,
                tag,
            },
            SampleCoverage::RestrictedTypedRoundTrip,
            Some("anonymous optional compound syntax only; native permission/meaning not proven"),
            TagQueryS2C::decode_body,
            |a, b| {
                a.transaction_id == b.transaction_id
                    && a.tag.as_ref().map(AnonymousCompound::as_network_nbt)
                        == b.tag.as_ref().map(AnonymousCompound::as_network_nbt)
            },
        )?;
    }
    matrix.typed(
        TakeItemEntityS2C {
            item_id: 23,
            player_id: 24,
            amount: 3,
        },
        TakeItemEntityS2C::decode,
    )?;
    Ok(())
}

fn group_c_128_to_143(matrix: &mut MatrixBuilder) -> Result<(), String> {
    use play_s2c_common_links::{
        ClientboundServerLinks, KnownLinkType, ServerLinkLabel, ServerLinkWire,
    };
    use play_s2c_items_trade_map::{ItemHolderSetWire, MapNameWire, SlotDisplayWire};
    use play_s2c_recipes_tags::{
        RecipePropertySetWire, StonecutterRecipeWire, UpdateRecipesS2C, UpdateTagsS2C,
    };
    matrix.reader_witness(
        display::TeleportEntity {
            entity_id: 30,
            position: DVec3::new(1.25, 64.0, -3.0),
            delta_movement: DVec3::new(0.0, -0.125, 0.0),
            yaw: 90.0,
            pitch: 0.0,
            flags: play::PlayerPositionFlags::Y_ROT,
            on_ground: false,
        },
        read_teleport,
    )?;
    let test_status = play_s2c_debug_test::TestInstanceBlockStatus {
        status: MapNameWire::literal("ok").map_err(|e| {
            packet_error::<play_s2c_debug_test::TestInstanceBlockStatus>("status", e)
        })?,
        size: Some([1, -2, 300]),
    };
    matrix.restricted(
        test_status,
        "literal Component + optional Vec3i; rich DFU Component remains rejected",
        |r| {
            exact_slice(
                r,
                play_s2c_debug_test::TestInstanceBlockStatus::<MapNameWire, [i32; 3]>::decode_exact,
            )
        },
    )?;
    matrix.reader_witness(
        play::TickingState {
            tick_rate: 20.0,
            is_frozen: true,
        },
        |r| {
            Ok(play::TickingState {
                tick_rate: r.read_f32()?,
                is_frozen: r.read_bool()?,
            })
        },
    )?;
    matrix.typed(
        play_s2c_scoreboard_border::TickingStepS2C { tick_steps: 40 },
        play_s2c_scoreboard_border::TickingStepS2C::decode_body,
    )?;
    matrix.typed(
        play_ext::Transfer {
            host: "example.invalid".into(),
            port: 25565,
        },
        |r| exact_slice(r, play_ext::Transfer::decode_payload),
    )?;

    let advancement = play_ext::Advancement {
        parent: Some("test:parent".into()),
        display: Some(play_ext::AdvancementDisplay {
            title: text("Title"),
            description: text("Description"),
            icon: inventory::ItemStackTemplate {
                item_id: 1,
                count: 1,
                patch: inventory::DataComponentPatch {
                    added: vec![],
                    removed: vec![],
                },
            },
            frame: play_ext::AdvancementFrame::Task,
            background: None,
            show_toast: true,
            hidden: false,
        }),
        requirements: vec![vec!["done".into()]],
        sends_telemetry_event: false,
    };
    matrix.restricted(
        play_ext::UpdateAdvancements {
            reset: false,
            added: vec![play_ext::PositionedAdvancement {
                id: "test:added".into(),
                advancement,
                x: 1.0,
                y: -2.0,
            }],
            removed: vec!["test:old".into()],
            progress: vec![play_ext::AdvancementProgress {
                id: "test:added".into(),
                criteria: vec![play_ext::CriterionProgress {
                    name: "done".into(),
                    achieved_at_millis: Some(123),
                }],
            }],
            show_advancements: true,
        },
        ADVANCEMENT_GAP,
        |r| {
            exact_slice(r, |body| {
                play_ext::UpdateAdvancements::decode_payload(&play_ext::ArrowWire26_3, body)
            })
        },
    )?;
    matrix.typed(
        multiplayer::UpdateAttributes {
            entity_id: 42,
            attributes: vec![multiplayer::AttributeSnapshot {
                attribute_id: 1,
                base_value: 20.0,
                modifiers: vec![multiplayer::AttributeModifier {
                    id: "test:mod".into(),
                    amount: 1.25,
                    operation: multiplayer::ModifierOperation::AddValue,
                }],
            }],
        },
        multiplayer::UpdateAttributes::decode_body,
    )?;
    let mob_effect = play_s2c_combat_effects::UpdateMobEffectS2C {
        entity_id: 42,
        effect_id: 1,
        effect_amplifier: 0,
        effect_duration_ticks: 200,
        tail: play_s2c_combat_effects::EffectTail::new(play_s2c_combat_effects::EffectFlags {
            ambient: false,
            visible: true,
            show_icon: true,
            blend: false,
        }),
    };
    matrix.typed(
        mob_effect,
        play_s2c_combat_effects::UpdateMobEffectS2C::decode,
    )?;
    let recipes = UpdateRecipesS2C {
        property_sets: vec![RecipePropertySetWire {
            key: Identifier::parse("test:prop")
                .map_err(|e| packet_error::<UpdateRecipesS2C>("prop key", e))?,
            items: vec![1],
        }],
        stonecutter_recipes: vec![StonecutterRecipeWire {
            input: ItemHolderSetWire::Direct(vec![1]),
            result: SlotDisplayWire::Item(1),
        }],
    };
    matrix.roundtrip_with(recipes, SampleCoverage::RestrictedTypedRoundTrip,
        Some("verified property-set + stonecutter display; transitive rich Component/unimplemented DCP rejected"),
        UpdateRecipesS2C::decode_body,
        |a, b| a.property_sets == b.property_sets && a.stonecutter_recipes == b.stonecutter_recipes)?;
    matrix.roundtrip_with(
        UpdateTagsS2C::empty(),
        SampleCoverage::RestrictedTypedRoundTrip,
        Some(
            "empty registry map only; nonempty registry keys/tag payloads require verified binding",
        ),
        UpdateTagsS2C::decode_body,
        |a, b| a.registries().is_empty() && b.registries().is_empty() && a.profile() == b.profile(),
    )?;
    matrix.typed(
        play_s2c_entities_motion::ProjectilePower {
            id: 15,
            acceleration_power: 0.125,
        },
        play_s2c_entities_motion::ProjectilePower::decode_body,
    )?;
    matrix.roundtrip_with(
        play_s2c_common_links::ClientboundCustomReportDetails {
            details: vec![
                ("test-key".into(), "test-value".into()),
                ("second".into(), "example".into()),
            ],
        },
        SampleCoverage::TypedRoundTrip,
        None,
        play_s2c_common_links::ClientboundCustomReportDetails::decode_body,
        |a, b| a.details == b.details,
    )?;
    let links = ClientboundServerLinks {
        links: vec![
            ServerLinkWire {
                label: ServerLinkLabel::Known(KnownLinkType::Website),
                link: "https://example.invalid".into(),
            },
            ServerLinkWire {
                label: ServerLinkLabel::CustomLiteral(
                    MapNameWire::literal("Docs")
                        .map_err(|e| packet_error::<ClientboundServerLinks>("label", e))?,
                ),
                link: "https://example.invalid/docs".into(),
            },
        ],
    };
    matrix.roundtrip_with(
        links,
        SampleCoverage::RestrictedTypedRoundTrip,
        Some("KnownLinkType + literal Component custom label; rich DFU Component rejected"),
        ClientboundServerLinks::decode_body,
        |a, b| a.links == b.links,
    )?;
    let waypoint = play_s2c_entities_motion::Waypoint {
        operation: play_s2c_entities_motion::WaypointOperation::Track,
        waypoint: play_s2c_entities_motion::TrackedWaypoint {
            identifier: play_s2c_entities_motion::WaypointIdentifier::Name("home".into()),
            icon: play_s2c_entities_motion::WaypointIcon {
                style: Identifier::minecraft("default")
                    .map_err(|e| packet_error::<play_s2c_entities_motion::Waypoint>("style", e))?,
                color: Some([255, 128, 0]),
            },
            payload: play_s2c_entities_motion::WaypointPayload::Vec3i([10, 64, -20]),
        },
    };
    matrix.typed(waypoint, |r| {
        exact_slice(
            r,
            play_s2c_entities_motion::Waypoint::<
                play_s2c_entities_motion::WaypointOperation,
                play_s2c_entities_motion::TrackedWaypoint,
            >::decode_exact,
        )
    })?;
    matrix.typed(dialog::ClearDialog, dialog::ClearDialog::decode_body)?;

    let reference = dialog::ShowDialog::from_registry_id(5)
        .map_err(|e| packet_error::<dialog::ShowDialog>("registry holder", e))?;
    matrix.restricted(reference, DIALOG_GAP, dialog::ShowDialog::decode_body)?;
    let inline = dialog::Dialog {
        base: dialog::DialogBase {
            title: text("Notice"),
            external_title: None,
            can_close_with_escape: true,
            pause: false,
            after_action: dialog::AfterAction::Close,
            body: vec![],
            inputs: vec![],
        },
        kind: dialog::DialogKind::Notice {
            action: dialog::ActionButton {
                label: text("OK"),
                tooltip: None,
                width: 150,
                action: None,
            },
        },
    };
    let inline = dialog::ShowDialog::new(&inline)
        .map_err(|e| packet_error::<dialog::ShowDialog>("inline", e))?;
    matrix.restricted(inline, DIALOG_GAP, dialog::ShowDialog::decode_body)?;
    Ok(())
}

/// Executes all supported concrete packet samples and returns all 48 rows,
/// including precise blocked/restricted/missing-decoder evidence.
pub fn inspect_play_s2c_group_c_encode_matrix() -> Result<PlayS2CGroupCMatrix, String> {
    verify_play_s2c_group_c()?;
    let mut matrix = MatrixBuilder::new();
    group_c_96_to_111(&mut matrix)?;
    group_c_112_to_127(&mut matrix)?;
    group_c_128_to_143(&mut matrix)?;
    matrix.finish()
}

/// Strict encoding-completeness gate: partial matrix success is not a
/// successful 48-packet encode matrix. Use inspect_* for actual counts.
pub fn run_play_s2c_group_c_encode_matrix() -> Result<usize, String> {
    let report = inspect_play_s2c_group_c_encode_matrix()?;
    let encoded = report.encoded_packets();
    if encoded != GROUP_C_COUNT {
        let blocked: Vec<_> = report
            .entries
            .iter()
            .filter(|row| row.coverage == SampleCoverage::Blocked)
            .map(|row| {
                format!(
                    "{} {}: {}",
                    row.descriptor.id,
                    row.descriptor.name,
                    row.gap.unwrap_or("unspecified")
                )
            })
            .collect();
        return Err(format!(
            "Group C encode HOLD: {encoded}/{GROUP_C_COUNT}; {}",
            blocked.join("; ")
        ));
    }
    Ok(encoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_48_actual_trait_ids_and_generated_names() {
        assert_eq!(verify_play_s2c_group_c().unwrap(), 48);
        let actual: Vec<_> = PLAY_S2C_GROUP_C.iter().map(|d| d.id).collect();
        assert_eq!(actual, (96..=143).collect::<Vec<_>>());
        assert_eq!(
            PLAY_S2C_GROUP_C.first().unwrap().name,
            "minecraft:set_chunk_cache_center"
        );
        assert_eq!(
            PLAY_S2C_GROUP_C.last().unwrap().name,
            "minecraft:show_dialog"
        );
    }

    #[test]
    fn matrix_real_encoders_and_explicit_blocked_rows() {
        let report = inspect_play_s2c_group_c_encode_matrix().unwrap();
        assert_eq!(report.entries.len(), 48);
        assert_eq!(report.encoded_packets(), 48);
        assert_eq!(report.typed_roundtrip_packets(), 39);
        assert_eq!(report.count(SampleCoverage::ReaderWitness), 9);
        assert_eq!(report.count(SampleCoverage::RawWrapper), 0);
        assert_eq!(report.count(SampleCoverage::Blocked), 0);
        for entry in &report.entries {
            assert!(entry.samples > 0);
        }
        eprintln!(
            "Group C: defined={} encoded={} typed={} (restricted={}) reader={} raw={} blocked={} samples={} packets_report_loaded={} all_official_reports_loaded={}",
            report.entries.len(),
            report.encoded_packets(),
            report.typed_roundtrip_packets(),
            report.count(SampleCoverage::RestrictedTypedRoundTrip),
            report.count(SampleCoverage::ReaderWitness),
            report.count(SampleCoverage::RawWrapper),
            report.count(SampleCoverage::Blocked),
            report.sample_count(),
            report.packets_report_loaded,
            report.all_official_reports_loaded
        );
        assert_eq!(run_play_s2c_group_c_encode_matrix().unwrap(), 48);
    }

    #[test]
    fn actual_world_blocks_and_scoreboard_golden_bodies() {
        use play_s2c_scoreboard_border::{
            ObjectiveChange, SetDisplayObjectiveS2C, SetObjectiveS2C, TickingStepS2C,
        };
        use play_s2c_world_blocks::{SetChunkCacheRadius, SetSimulationDistance};
        assert_eq!(
            &encode_packet(&SetChunkCacheRadius { radius: 300 }).unwrap()[..],
            &[0xac, 0x02]
        );
        assert_eq!(
            &encode_packet(&SetSimulationDistance {
                simulation_distance: 12
            })
            .unwrap()[..],
            &[12]
        );
        assert_eq!(
            &encode_packet(&SetDisplayObjectiveS2C {
                slot: 1,
                objective_name: "x".into()
            })
            .unwrap()[..],
            &[1, 1, b'x']
        );
        assert_eq!(
            &encode_packet(&SetObjectiveS2C {
                objective_name: "x".into(),
                change: ObjectiveChange::Remove
            })
            .unwrap()[..],
            &[1, b'x', 1]
        );
        assert_eq!(
            &encode_packet(&TickingStepS2C { tick_steps: 300 }).unwrap()[..],
            &[0xac, 0x02]
        );
        assert!(SetChunkCacheRadius::decode_body(&mut PacketReader::new(&[1, 0])).is_err());
        assert!(
            SetDisplayObjectiveS2C::decode_body(&mut PacketReader::new(&[1, 1, b'x', 0])).is_err()
        );
        assert!(SetObjectiveS2C::decode_body(&mut PacketReader::new(&[1, b'x', 0])).is_err());
    }

    #[test]
    fn actual_recipe_tag_codec_supported_and_held_branches() {
        use play_s2c_recipes_tags::{
            AnonymousCompound, TagQueryS2C, UpdateRecipesS2C, UpdateTagsS2C,
        };
        let null = TagQueryS2C {
            transaction_id: 7,
            tag: None,
        };
        assert_eq!(&encode_packet(&null).unwrap()[..], &[7, 0]);
        let compound = TagQueryS2C {
            transaction_id: 7,
            tag: Some(AnonymousCompound::new_checked(&[10, 0]).unwrap()),
        };
        let encoded = encode_packet(&compound).unwrap();
        assert_eq!(&encoded[..], &[7, 10, 0]);
        let decoded = TagQueryS2C::decode_body(&mut PacketReader::new(&encoded)).unwrap();
        assert_eq!(decoded.transaction_id, 7);
        assert_eq!(decoded.tag.unwrap().as_network_nbt(), &[10, 0]);
        assert!(TagQueryS2C::decode_body(&mut PacketReader::new(&[7, 10])).is_err());
        assert_eq!(&encode_packet(&UpdateTagsS2C::empty()).unwrap()[..], &[0]);
        assert!(UpdateTagsS2C::decode_body(&mut PacketReader::new(&[1, 0])).is_err());
        let empty_recipes = UpdateRecipesS2C::decode_body(&mut PacketReader::new(&[0, 0])).unwrap();
        assert_eq!(
            empty_recipes.counts(),
            play_s2c_recipes_tags::RecipeUpdateCounts {
                property_sets: 0,
                stonecutter_recipes: 0
            }
        );
        assert!(UpdateRecipesS2C::decode_body(&mut PacketReader::new(&[1, 0])).is_err());
    }

    #[test]
    fn configured_nested_missing_not_fake_acceptance() {
        let a: ProtocolResult<play_s2c_debug_test::TestInstanceBlockStatus> =
            play_s2c_debug_test::TestInstanceBlockStatus::decode_exact(&[]);
        let b: ProtocolResult<play_s2c_entities_motion::Waypoint> =
            play_s2c_entities_motion::Waypoint::<
                play_s2c_entities_motion::WaypointOperation,
                play_s2c_entities_motion::TrackedWaypoint,
            >::decode_exact(&[]);
        assert!(a.is_err());
        assert!(b.is_err());
        assert!(
            play_s2c_combat_effects::UpdateMobEffectS2C::decode(&mut PacketReader::new(&[
                1, 40, 0, 20, 0
            ]))
            .is_err()
        );
    }

    #[test]
    fn duplicate_health_binding_and_quantized_motion() {
        let a = multiplayer::SetHealth {
            health: 11.5,
            food: 18,
            saturation: 3.0,
        };
        let b = vanilla_play::SetHealthS2C {
            health: 11.5,
            food: 18,
            saturation: 3.0,
        };
        assert_eq!(
            <multiplayer::SetHealth as ClientboundPacket>::PACKET_ID,
            <vanilla_play::SetHealthS2C as ClientboundPacket>::PACKET_ID
        );
        assert_eq!(encode_packet(&a).unwrap(), encode_packet(&b).unwrap());

        let motion = multiplayer::SetEntityMotion {
            entity_id: 12,
            motion: DVec3::new(0.25, -0.5, 1.5),
        };
        let body = encode_packet(&motion).unwrap();
        let mut reader = PacketReader::new(&body);
        let decoded = multiplayer::SetEntityMotion::decode_body(&mut reader).unwrap();
        assert!(reader.is_empty());
        assert_eq!(decoded.entity_id, motion.entity_id);
        assert!((decoded.motion - motion.motion).length() < 1e-3);
    }
}
