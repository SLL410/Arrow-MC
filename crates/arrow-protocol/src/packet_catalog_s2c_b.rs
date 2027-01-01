#![forbid(unsafe_code)]

//! Play clientbound Group B: state-local descriptor and local codec fixture audit.
//! A successful local round trip does not establish Java codec parity, native
//! registry/recipient binding, dispatch, or observed client acceptance. Native
//! evidence gates in the packet modules are deliberately not bypassed.

use crate::generated;
use crate::nbt::NbtTag;
use crate::packets::{
    ClientboundPacket, display, hud_audio, inventory, multiplayer, nested_codecs_verified_a,
    nested_codecs_verified_b, play, play_ext, play_s2c_chat_screens, play_s2c_combat_effects,
    play_s2c_common_links, play_s2c_entities_motion, play_s2c_items_trade_map,
    play_s2c_recipes_tags, play_s2c_scoreboard_border, play_s2c_world_blocks,
};
use crate::state::{PacketDirection, ProtocolState};
use crate::types::{
    Angle, BitSet, BlockPos, DEFAULT_MAX_STRING_CHARS, Identifier, PacketReader, ProtocolError,
    ProtocolResult,
};
use bytes::BytesMut;
use glam::DVec3;
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayS2CDescriptorB {
    pub id: i32,
    pub name: &'static str,
    pub type_name: &'static str,
}

pub const GROUP_B_FIRST: i32 = 48;
pub const GROUP_B_LAST: i32 = 95;
pub const GROUP_B_LEN: usize = 48;

type Case = Result<FixtureEvidence, String>;
type CaseFn = fn() -> Case;

// Each entry binds the actual trait, state and fixture together. Names/order
// come from docs/PROTOCOL_26_3_VERIFY_REPORT.json, not a numeric literal table.
macro_rules! group_b {
    ($($packet:ty, $key:literal, $case:ident;)+) => {
        pub const PLAY_S2C_GROUP_B: [PlayS2CDescriptorB; GROUP_B_LEN] = [
            $(PlayS2CDescriptorB {
                id: <$packet as ClientboundPacket>::PACKET_ID,
                name: $key, type_name: stringify!($packet),
            },)+
        ];
        const STATES: [ProtocolState; GROUP_B_LEN] = [
            $(<$packet as ClientboundPacket>::STATE,)+
        ];
        const CASES: [CaseFn; GROUP_B_LEN] = [$($case,)+];
    };
}
group_b! {
    hud_audio::LevelParticles, "minecraft:level_particles", particle_case;
    play_s2c_world_blocks::LightUpdate, "minecraft:light_update", light_case;
    play::PlayLogin, "minecraft:login", login_case;
    play_s2c_common_links::ClientboundLowDiskSpaceWarning, "minecraft:low_disk_space_warning", low_disk_case;
    play_s2c_items_trade_map::MapItemDataS2C, "minecraft:map_item_data", map_case;
    play_s2c_items_trade_map::MerchantOffersS2C, "minecraft:merchant_offers", merchant_case;
    display::MoveEntityPos, "minecraft:move_entity_pos", entity_pos_case;
    display::MoveEntityPosRot, "minecraft:move_entity_pos_rot", entity_pos_rot_case;
    play_s2c_entities_motion::MoveMinecartAlongTrack, "minecraft:move_minecart_along_track", minecart_case;
    multiplayer::MoveEntityRot, "minecraft:move_entity_rot", entity_rot_case;
    play_s2c_entities_motion::MoveVehicle, "minecraft:move_vehicle", vehicle_case;
    play_s2c_chat_screens::ClientboundOpenBook, "minecraft:open_book", book_case;
    inventory::OpenScreen, "minecraft:open_screen", open_screen_case;
    play_s2c_chat_screens::ClientboundOpenSignEditor, "minecraft:open_sign_editor", sign_case;
    play_s2c_common_links::ClientboundPing, "minecraft:ping", ping_case;
    play_s2c_common_links::ClientboundPongResponse, "minecraft:pong_response", pong_case;
    play_s2c_items_trade_map::PlaceGhostRecipeS2C, "minecraft:place_ghost_recipe", ghost_case;
    play::PlayerAbilities, "minecraft:player_abilities", abilities_case;
    play_s2c_chat_screens::ClientboundPlayerChat, "minecraft:player_chat", chat_case;
    play_s2c_combat_effects::PlayerCombatEndS2C, "minecraft:player_combat_end", combat_end_case;
    play_s2c_combat_effects::PlayerCombatEnterS2C, "minecraft:player_combat_enter", combat_enter_case;
    play_s2c_combat_effects::PlayerCombatKillS2C, "minecraft:player_combat_kill", combat_kill_case;
    multiplayer::PlayerInfoRemove, "minecraft:player_info_remove", info_remove_case;
    multiplayer::PlayerInfoUpdate, "minecraft:player_info_update", info_update_case;
    play_s2c_entities_motion::PlayerLookAt, "minecraft:player_look_at", look_case;
    play::PlayerPosition, "minecraft:player_position", position_case;
    play_s2c_entities_motion::PlayerRotation, "minecraft:player_rotation", rotation_case;
    play_s2c_recipes_tags::RecipeBookAddS2C, "minecraft:recipe_book_add", recipe_add_case;
    play_s2c_recipes_tags::RecipeBookRemoveS2C, "minecraft:recipe_book_remove", recipe_remove_case;
    play_s2c_recipes_tags::RecipeBookSettingsS2C, "minecraft:recipe_book_settings", recipe_settings_case;
    display::RemoveEntities, "minecraft:remove_entities", remove_entities_case;
    play_s2c_combat_effects::RemoveMobEffectS2C, "minecraft:remove_mob_effect", remove_effect_case;
    play_s2c_scoreboard_border::ResetScoreS2C, "minecraft:reset_score", reset_score_case;
    hud_audio::ResourcePackPop, "minecraft:resource_pack_pop", pack_pop_case;
    play::PlayResourcePackPush, "minecraft:resource_pack_push", pack_push_case;
    play_s2c_common_links::ClientboundPostEffects, "minecraft:post_effects", post_effects_case;
    play::Respawn, "minecraft:respawn", respawn_case;
    multiplayer::RotateHead, "minecraft:rotate_head", head_case;
    play_ext::SectionBlocksUpdate, "minecraft:section_blocks_update", section_case;
    play_s2c_recipes_tags::SelectAdvancementsTabS2C, "minecraft:select_advancements_tab", advancements_case;
    play_s2c_common_links::ClientboundServerData, "minecraft:server_data", server_data_case;
    play::SetActionBarText, "minecraft:set_action_bar_text", action_bar_case;
    play_ext::SetBorderCenter, "minecraft:set_border_center", border_center_case;
    play_s2c_scoreboard_border::SetBorderLerpSizeS2C, "minecraft:set_border_lerp_size", border_lerp_case;
    play_ext::SetBorderSize, "minecraft:set_border_size", border_size_case;
    play_s2c_scoreboard_border::SetBorderWarningDelayS2C, "minecraft:set_border_warning_delay", border_delay_case;
    play_s2c_scoreboard_border::SetBorderWarningDistanceS2C, "minecraft:set_border_warning_distance", border_distance_case;
    multiplayer::SetCamera, "minecraft:set_camera", camera_case;
}

pub fn verify_play_s2c_group_b() -> Result<usize, String> {
    let mut ids = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut types = BTreeSet::new();
    for ((expected, row), state) in (GROUP_B_FIRST..=GROUP_B_LAST)
        .zip(PLAY_S2C_GROUP_B)
        .zip(STATES)
    {
        if state != ProtocolState::Play
            || row.id != expected
            || !ids.insert(row.id)
            || !names.insert(row.name)
            || !types.insert(row.type_name)
        {
            return Err(format!(
                "descriptor mismatch: {row:?}, expected Play {expected}"
            ));
        }
        if generated::packet_id(ProtocolState::Play, PacketDirection::Clientbound, row.name)
            != Some(row.id)
            || generated::packet_name(ProtocolState::Play, PacketDirection::Clientbound, row.id)
                != Some(row.name)
        {
            return Err(format!("generated packet table disagrees: {row:?}"));
        }
    }
    if ids.len() != GROUP_B_LEN {
        return Err(format!(
            "expected {GROUP_B_LEN} distinct descriptors, found {}",
            ids.len()
        ));
    }
    Ok(ids.len())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixtureMode {
    // Existing packet decoder consumed every byte.
    PacketDecoder,
    // Packet type is encode-only; a bounded local fixture reader reconstructed it.
    FixtureReader,
    // Existing decoder for explicitly available (e.g. empty nested list) branch.
    LimitedBranch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FixtureEvidence {
    LocalRoundTrip {
        mode: FixtureMode,
        cases: usize,
        bytes: usize,
    },
    StrictRejected {
        reason: &'static str,
        candidate_roundtrip: bool,
    },
    NativeRequired {
        reason: &'static str,
    },
    Failed {
        detail: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PacketFixtureB {
    pub descriptor: PlayS2CDescriptorB,
    pub evidence: FixtureEvidence,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NestedEvidenceB {
    pub a_missing_evidence_refusals: usize,
    pub a_semantic_constructor_roundtrips: usize,
    // A has no native adapter/fixture in this lane.
    pub a_native_wire_roundtrip: bool,
    // Physical 4x2 boolean slots only, not category semantic mapping.
    pub b_physical_roundtrip_bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayS2CMatrixB {
    pub rows: Vec<PacketFixtureB>,
    pub nested: NestedEvidenceB,
    pub motion_module_outside_group_b_cases: usize,
    pub packets_report_loaded: bool,
}

impl PlayS2CMatrixB {
    pub fn roundtrip_packets(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| matches!(row.evidence, FixtureEvidence::LocalRoundTrip { .. }))
            .count()
    }
    pub fn blocked_packets(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| {
                matches!(
                    row.evidence,
                    FixtureEvidence::StrictRejected { .. } | FixtureEvidence::NativeRequired { .. }
                )
            })
            .count()
    }
    pub fn failed_packets(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| matches!(row.evidence, FixtureEvidence::Failed { .. }))
            .count()
    }
}

// This detailed audit is useful even on HOLD; a failed fixture is not silently
// swallowed or counted as a positive. The strict wrapper below refuses partials.
pub fn collect_play_s2c_group_b_matrix() -> Result<PlayS2CMatrixB, String> {
    verify_play_s2c_group_b()?;
    let rows = PLAY_S2C_GROUP_B
        .into_iter()
        .zip(CASES)
        .map(|(descriptor, case)| {
            let evidence = match case() {
                Ok(evidence) => evidence,
                Err(detail) => FixtureEvidence::Failed { detail },
            };
            PacketFixtureB {
                descriptor,
                evidence,
            }
        })
        .collect();
    Ok(PlayS2CMatrixB {
        rows,
        nested: exercise_nested()?,
        motion_module_outside_group_b_cases: exercise_motion_module_positive()?,
        packets_report_loaded: generated::REPORTS_PACKETS_LOADED,
    })
}

pub fn run_play_s2c_group_b_encode_matrix() -> Result<usize, String> {
    let matrix = collect_play_s2c_group_b_matrix()?;
    let passed = matrix.roundtrip_packets();
    if passed != GROUP_B_LEN || !matrix.nested.a_native_wire_roundtrip {
        let gaps: Vec<_> = matrix
            .rows
            .iter()
            .filter_map(|r| {
                if matches!(r.evidence, FixtureEvidence::LocalRoundTrip { .. }) {
                    None
                } else {
                    Some(format!("{}: {:?}", r.descriptor.name, r.evidence))
                }
            })
            .collect();
        return Err(format!(
            "Group B HOLD: {passed}/{GROUP_B_LEN} local rounds; {} blocked, {} failed; \
            nested A native wire unavailable; {}",
            matrix.blocked_packets(),
            matrix.failed_packets(),
            gaps.join("; ")
        ));
    }
    Ok(passed)
}

fn err(error: ProtocolError) -> String {
    error.to_string()
}
fn bad(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}

fn encode<T: ClientboundPacket>(packet: &T) -> Result<BytesMut, String> {
    if T::STATE != ProtocolState::Play {
        return Err(format!("fixture is not Play, id {}", T::PACKET_ID));
    }
    let mut bytes = BytesMut::new();
    ClientboundPacket::encode(packet, &mut bytes).map_err(err)?;
    Ok(bytes)
}
fn round<T: ClientboundPacket>(
    packet: &T,
    decoder: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<T>,
) -> Result<usize, String> {
    let bytes = encode(packet)?;
    let mut reader = PacketReader::new(&bytes);
    let decoded = decoder(&mut reader).map_err(err)?;
    if !reader.is_empty() {
        return Err(format!(
            "fixture {} left {} bytes",
            T::PACKET_ID,
            reader.remaining()
        ));
    }
    if encode(&decoded)? != bytes {
        return Err(format!("fixture {} replay mismatch", T::PACKET_ID));
    }
    Ok(bytes.len())
}
fn exact_round<T: ClientboundPacket>(
    packet: &T,
    decoder: impl FnOnce(&[u8]) -> ProtocolResult<T>,
) -> Result<usize, String> {
    let bytes = encode(packet)?;
    // These existing decode_payload methods explicitly require full consumption.
    let decoded = decoder(&bytes).map_err(err)?;
    if encode(&decoded)? != bytes {
        return Err(format!("fixture {} replay mismatch", T::PACKET_ID));
    }
    Ok(bytes.len())
}
fn local(mode: FixtureMode, bytes: &[usize]) -> Case {
    Ok(FixtureEvidence::LocalRoundTrip {
        mode,
        cases: bytes.len(),
        bytes: bytes.iter().sum(),
    })
}
fn fixture_id(value: &str) -> Result<Identifier, String> {
    Identifier::parse(value).map_err(err)
}
fn bounded_count(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<usize> {
    let n = r.read_varint()?;
    if n < 0 {
        return Err(ProtocolError::NegativeLength(n));
    }
    let n = n as usize;
    if n > max {
        return Err(ProtocolError::LengthExceedsLimit { len: n, max });
    }
    Ok(n)
}

fn particle_case() -> Case {
    use hud_audio::{LevelParticles, ParticleOptions, ParticleRandomizationType};
    // crit (13) is a reported unit-options branch in the existing pinned
    // particle_registry_fix source. This is a local fixture, not native proof
    // of the complete ParticleTypes registry or stream codec.
    const CRIT_REPORTED_UNIT: i32 = 13;
    let packet = LevelParticles {
        particle: ParticleOptions::simple(CRIT_REPORTED_UNIT).map_err(err)?,
        override_limiter: true,
        always_show: false,
        position: [1.25, 2.0, -3.5],
        offset: [0.1, 0.2, 0.3],
        max_speed: [0.01, 0.02, 0.03],
        count: 300,
        randomization_type: ParticleRandomizationType::AlternativeWithSpeed,
    };
    local(
        FixtureMode::LimitedBranch,
        &[round(&packet, |r| {
            LevelParticles::decode_body_with(r, |id, _| {
                if id == CRIT_REPORTED_UNIT {
                    Ok(Vec::new())
                } else {
                    Err(bad("fixture expected reported unit particle", id))
                }
            })
        })?],
    )
}
fn light_case() -> Case {
    use play_s2c_world_blocks::{LightProfile, LightUpdate, LightUpdateData};
    let profile = LightProfile {
        section_min_y: -4,
        section_count: 24,
        has_sky: true,
    };
    let packet = LightUpdate {
        x: -1,
        z: 300,
        profile,
        light: LightUpdateData {
            sky_y_mask: BitSet::from_words(vec![2]),
            block_y_mask: BitSet::new(),
            empty_sky_y_mask: BitSet::new(),
            empty_block_y_mask: BitSet::from_words(vec![4]),
            sky_updates: vec![[7; 2048]],
            block_updates: Vec::new(),
        },
    };
    local(
        FixtureMode::PacketDecoder,
        &[round(&packet, |r| LightUpdate::decode_body(r, profile))?],
    )
}
fn spawn_fixture() -> Result<play::CommonPlayerSpawnInfo, String> {
    Ok(play::CommonPlayerSpawnInfo {
        dimension_type: 1,
        dimension_name: fixture_id("fixture:world")?,
        hashed_seed: -17,
        game_mode: 2,
        previous_game_mode: Some(0),
        is_debug: false,
        is_flat: true,
        death_location: Some((
            fixture_id("fixture:other")?,
            BlockPos { x: -4, y: 70, z: 3 },
        )),
        portal_cooldown: 300,
        sea_level: 63,
    })
}
fn mode(v: i32) -> ProtocolResult<u8> {
    if !(0..=3).contains(&v) {
        return Err(bad("fixture game mode", v));
    }
    Ok(v as u8)
}
fn read_spawn(r: &mut PacketReader<'_>) -> ProtocolResult<play::CommonPlayerSpawnInfo> {
    let dimension_type = r.read_varint()?;
    let dimension_name = r.read_identifier()?;
    let hashed_seed = r.read_i64()?;
    let game_mode = mode(r.read_varint()?)?;
    let previous_game_mode = r.read_optional_varint()?.map(mode).transpose()?;
    let is_debug = r.read_bool()?;
    let is_flat = r.read_bool()?;
    let death_location = if r.read_bool()? {
        Some((r.read_identifier()?, r.read_block_pos()?))
    } else {
        None
    };
    Ok(play::CommonPlayerSpawnInfo {
        dimension_type,
        dimension_name,
        hashed_seed,
        game_mode,
        previous_game_mode,
        is_debug,
        is_flat,
        death_location,
        portal_cooldown: r.read_varint()?,
        sea_level: r.read_varint()?,
    })
}
fn read_login(r: &mut PacketReader<'_>) -> ProtocolResult<play::PlayLogin> {
    let entity_id = r.read_i32()?;
    let is_hardcore = r.read_bool()?;
    let n = bounded_count(r, 16)?;
    let mut dimension_names = Vec::with_capacity(n);
    for _ in 0..n {
        dimension_names.push(r.read_identifier()?);
    }
    Ok(play::PlayLogin {
        entity_id,
        is_hardcore,
        dimension_names,
        max_players: r.read_varint()?,
        view_distance: r.read_varint()?,
        simulation_distance: r.read_varint()?,
        reduced_debug_info: r.read_bool()?,
        enable_respawn_screen: r.read_bool()?,
        do_limited_crafting: r.read_bool()?,
        spawn_info: read_spawn(r)?,
        online_mode: r.read_bool()?,
        enforces_secure_chat: r.read_bool()?,
    })
}
fn login_case() -> Case {
    let packet = play::PlayLogin {
        entity_id: 300,
        is_hardcore: true,
        dimension_names: vec![fixture_id("fixture:world")?, fixture_id("fixture:other")?],
        max_players: 40,
        view_distance: 12,
        simulation_distance: 8,
        reduced_debug_info: false,
        enable_respawn_screen: true,
        do_limited_crafting: false,
        spawn_info: spawn_fixture()?,
        online_mode: true,
        enforces_secure_chat: false,
    };
    local(FixtureMode::FixtureReader, &[round(&packet, read_login)?])
}
fn low_disk_case() -> Case {
    use play_s2c_common_links::ClientboundLowDiskSpaceWarning as P;
    local(FixtureMode::PacketDecoder, &[round(&P, P::decode_body)?])
}
fn map_case() -> Case {
    use play_s2c_items_trade_map::{MapItemDataS2C, MapPatchWire};
    let packet = MapItemDataS2C {
        map_id: 300,
        scale: 2,
        locked: true,
        decorations: Some(Vec::new()),
        color_patch: Some(MapPatchWire {
            columns: 2,
            rows: 2,
            start_x: 4,
            start_y: 7,
            data: vec![1, 2, 3, 4],
        }),
    };
    let other = MapItemDataS2C {
        map_id: 1,
        scale: 0,
        locked: false,
        decorations: None,
        color_patch: None,
    };
    local(
        FixtureMode::LimitedBranch,
        &[
            round(&packet, MapItemDataS2C::decode)?,
            round(&other, MapItemDataS2C::decode)?,
        ],
    )
}
fn merchant_case() -> Case {
    use play_s2c_items_trade_map::MerchantOffersS2C as P;
    let packet = P {
        container_id: 300,
        offers: vec![],
        villager_level: 3,
        villager_xp: 55,
        show_progress: true,
        can_restock: false,
    };
    // Non-empty MerchantOffer requires a verified item/cost codec.
    local(FixtureMode::LimitedBranch, &[round(&packet, P::decode)?])
}
fn read_delta(r: &mut PacketReader<'_>) -> ProtocolResult<(bool, display::VecDelta)> {
    let packed = r.read_varint()?;
    if !(0..=33).contains(&packed) {
        return Err(bad("fixture delta steps", packed));
    }
    let ground = packed & 1 != 0;
    let count = (packed >> 1) as usize;
    let delta = if count == 0 {
        display::VecDelta::Linear {
            delta_x: r.read_i16()?,
            delta_y: r.read_i16()?,
            delta_z: r.read_i16()?,
        }
    } else {
        let mut steps = Vec::with_capacity(count);
        for _ in 0..count {
            steps.push(display::DeltaStep {
                tick_offset: r.read_varint()?,
                delta_x: r.read_i16()?,
                delta_y: r.read_i16()?,
                delta_z: r.read_i16()?,
            });
        }
        display::VecDelta::Stepped(steps)
    };
    Ok((ground, delta))
}
fn read_entity_pos(r: &mut PacketReader<'_>) -> ProtocolResult<display::MoveEntityPos> {
    let entity_id = r.read_varint()?;
    let (on_ground, delta) = read_delta(r)?;
    Ok(display::MoveEntityPos {
        entity_id,
        delta,
        on_ground,
    })
}
fn read_entity_pos_rot(r: &mut PacketReader<'_>) -> ProtocolResult<display::MoveEntityPosRot> {
    let entity_id = r.read_varint()?;
    let (on_ground, delta) = read_delta(r)?;
    Ok(display::MoveEntityPosRot {
        entity_id,
        delta,
        on_ground,
        yaw: r.read_angle()?,
        pitch: r.read_angle()?,
    })
}
fn entity_pos_case() -> Case {
    let linear = display::MoveEntityPos {
        entity_id: 300,
        on_ground: true,
        delta: display::VecDelta::Linear {
            delta_x: -4096,
            delta_y: 123,
            delta_z: 2,
        },
    };
    let stepped = display::MoveEntityPos {
        entity_id: 17,
        on_ground: false,
        delta: display::VecDelta::Stepped(vec![
            display::DeltaStep {
                tick_offset: 2,
                delta_x: 1,
                delta_y: -7,
                delta_z: 4,
            },
            display::DeltaStep {
                tick_offset: 4,
                delta_x: 2,
                delta_y: 5,
                delta_z: -6,
            },
        ]),
    };
    local(
        FixtureMode::FixtureReader,
        &[
            round(&linear, read_entity_pos)?,
            round(&stepped, read_entity_pos)?,
        ],
    )
}
fn entity_pos_rot_case() -> Case {
    let packet = display::MoveEntityPosRot {
        entity_id: 301,
        on_ground: true,
        yaw: Angle(128),
        pitch: Angle(200),
        delta: display::VecDelta::Linear {
            delta_x: 1,
            delta_y: -2,
            delta_z: 3,
        },
    };
    local(
        FixtureMode::FixtureReader,
        &[round(&packet, read_entity_pos_rot)?],
    )
}
fn minecart_case() -> Case {
    use play_s2c_entities_motion::{MinecartStep, MoveMinecartAlongTrack};
    let packet = MoveMinecartAlongTrack {
        entity_id: 300,
        lerp_steps: vec![MinecartStep {
            position: [1.5, 64.0, -2.25],
            movement: [0.25, 0.0, -0.5],
            y_rot: 64,
            x_rot: -12,
            weight: 0.75,
        }],
    };
    local(
        FixtureMode::PacketDecoder,
        &[exact_round(
            &packet,
            MoveMinecartAlongTrack::<MinecartStep>::decode_exact,
        )?],
    )
}
fn entity_rot_case() -> Case {
    use multiplayer::MoveEntityRot as P;
    local(
        FixtureMode::PacketDecoder,
        &[round(
            &P {
                entity_id: 300,
                yaw: Angle(120),
                pitch: Angle(5),
                on_ground: true,
            },
            P::decode_body,
        )?],
    )
}
fn vehicle_case() -> Case {
    use play_s2c_entities_motion::{MoveVehicle, PositionAndRotation};
    let packet = MoveVehicle {
        moving_to: PositionAndRotation {
            position: [1.5, 64.0, -2.25],
            y_rot: 90.0,
            x_rot: -15.0,
        },
    };
    local(
        FixtureMode::PacketDecoder,
        &[exact_round(
            &packet,
            MoveVehicle::<PositionAndRotation>::decode_exact,
        )?],
    )
}
fn book_case() -> Case {
    use play_s2c_chat_screens::{ClientboundOpenBook as P, HandView};
    local(
        FixtureMode::PacketDecoder,
        &[
            round(
                &P {
                    hand: HandView::MainHand,
                },
                P::decode_body,
            )?,
            round(
                &P {
                    hand: HandView::OffHand,
                },
                P::decode_body,
            )?,
        ],
    )
}
fn open_screen_case() -> Case {
    let packet = inventory::OpenScreen {
        container_id: 300,
        menu_type: 0,
        title: inventory::NetworkNbt::from_nbt_tag(&NbtTag::String("fixture title".into()))
            .map_err(err)?,
    };
    local(
        FixtureMode::PacketDecoder,
        &[round(&packet, inventory::OpenScreen::decode_body)?],
    )
}
fn sign_case() -> Case {
    use play_s2c_chat_screens::{ClientboundOpenSignEditor as P, SignSlotView};
    local(
        FixtureMode::PacketDecoder,
        &[
            round(
                &P {
                    pos: BlockPos::new(1, 64, -2),
                    slot: SignSlotView::Front,
                },
                P::decode_body,
            )?,
            round(
                &P {
                    pos: BlockPos::new(-3, 12, 7),
                    slot: SignSlotView::Back,
                },
                P::decode_body,
            )?,
        ],
    )
}
fn ping_case() -> Case {
    use play_s2c_common_links::ClientboundPing as P;
    local(
        FixtureMode::PacketDecoder,
        &[round(&P { id: -300 }, P::decode_body)?],
    )
}
fn pong_case() -> Case {
    use play_s2c_common_links::ClientboundPongResponse as P;
    local(
        FixtureMode::PacketDecoder,
        &[round(
            &P {
                time: 0x0102_0304_0506_0708,
            },
            P::decode_body,
        )?],
    )
}
fn ghost_case() -> Case {
    use play_s2c_items_trade_map::{PlaceGhostRecipeS2C as P, RecipeDisplayWire, SlotDisplayWire};
    let packet = P {
        container_id: 300,
        display: RecipeDisplayWire::Furnace {
            ingredient: SlotDisplayWire::Empty,
            fuel: SlotDisplayWire::AnyFuel,
            result: SlotDisplayWire::Item(7),
            station: SlotDisplayWire::Empty,
            duration: 200,
            experience: 0.5,
        },
    };
    local(FixtureMode::LimitedBranch, &[round(&packet, P::decode)?])
}
fn abilities_case() -> Case {
    let packet = play::PlayerAbilities {
        flags: play::PlayerAbilityFlags::ALLOW_FLYING | play::PlayerAbilityFlags::CREATIVE_MODE,
        flying_speed: 0.05,
        field_of_view_modifier: 0.12,
    };
    local(
        FixtureMode::FixtureReader,
        &[round(&packet, |r| {
            let bits = r.read_u8()?;
            let flags = play::PlayerAbilityFlags::from_bits(bits)
                .ok_or(bad("fixture ability flags", i32::from(bits)))?;
            Ok(play::PlayerAbilities {
                flags,
                flying_speed: r.read_f32()?,
                field_of_view_modifier: r.read_f32()?,
            })
        })?],
    )
}
fn chat_case() -> Case {
    use nested_codecs_verified_b::{
        FilterMaskWire, PackedMessageSignature, SignedMessageBodyPackedWire,
    };
    use play_s2c_chat_screens::{ChatTypeWire, ClientboundPlayerChat as P};
    use play_s2c_items_trade_map::MapNameWire;
    let packet = P {
        global_index: 7,
        sender: Uuid::from_u128(2),
        index: 3,
        signature: None,
        signed_body: SignedMessageBodyPackedWire {
            content: "fixture".into(),
            timestamp_millis: 123,
            salt: 9,
            last_seen: vec![PackedMessageSignature::Cached(0)],
        },
        unsigned_content: None,
        filter: FilterMaskWire::PassThrough,
        chat_type: ChatTypeWire::Reference(0),
        name: MapNameWire::literal("sender").map_err(err)?,
        target_name: None,
    };
    local(
        FixtureMode::LimitedBranch,
        &[round(&packet, P::decode_body)?],
    )
}
fn combat_end_case() -> Case {
    use play_s2c_combat_effects::PlayerCombatEndS2C as P;
    local(
        FixtureMode::PacketDecoder,
        &[round(&P { duration: 300 }, P::decode)?],
    )
}
fn combat_enter_case() -> Case {
    use play_s2c_combat_effects::PlayerCombatEnterS2C as P;
    local(FixtureMode::PacketDecoder, &[round(&P, P::decode)?])
}
fn combat_kill_case() -> Case {
    use play_s2c_combat_effects::{PlayerCombatKillS2C, TrustedComponentWire};
    let packet = PlayerCombatKillS2C {
        player_id: 300,
        message: TrustedComponentWire::literal("fixture \u{1f600}").map_err(err)?,
    };
    local(
        FixtureMode::LimitedBranch,
        &[round(&packet, PlayerCombatKillS2C::decode)?],
    )
}
fn info_remove_case() -> Case {
    use multiplayer::PlayerInfoRemove as P;
    local(
        FixtureMode::PacketDecoder,
        &[round(
            &P {
                ids: vec![Uuid::from_u128(17), Uuid::from_u128(18)],
            },
            P::decode_body,
        )?],
    )
}
fn info_update_case() -> Case {
    use multiplayer::{GameMode, PlayerInfoActions, PlayerInfoEntry, PlayerInfoUpdate};
    let entry = PlayerInfoEntry {
        id: Uuid::from_u128(17),
        add_player: None,
        initialize_chat: None,
        game_mode: Some(GameMode::Adventure),
        listed: Some(true),
        latency: Some(300),
        display_name: Some(Some(NbtTag::String("fixture".into()))),
        list_order: Some(7),
        show_hat: Some(false),
    };
    let actions = PlayerInfoActions::UPDATE_GAME_MODE
        | PlayerInfoActions::UPDATE_LISTED
        | PlayerInfoActions::UPDATE_LATENCY
        | PlayerInfoActions::UPDATE_DISPLAY_NAME
        | PlayerInfoActions::UPDATE_LIST_ORDER
        | PlayerInfoActions::UPDATE_HAT;
    let packet = PlayerInfoUpdate {
        actions,
        entries: vec![entry],
    };
    local(
        FixtureMode::LimitedBranch,
        &[round(&packet, PlayerInfoUpdate::decode_body)?],
    )
}
fn look_case() -> Case {
    use play_s2c_entities_motion::{EntityAnchor, PlayerLookAt};
    let packet = PlayerLookAt {
        from_anchor: EntityAnchor::Eyes,
        x: 1.0,
        y: 2.0,
        z: 3.0,
        target: Some((17, EntityAnchor::Feet)),
    };
    local(
        FixtureMode::PacketDecoder,
        &[exact_round(
            &packet,
            PlayerLookAt::<EntityAnchor>::decode_exact,
        )?],
    )
}
fn position_case() -> Case {
    let packet = play::PlayerPosition {
        teleport_id: 300,
        position: DVec3::new(1.5, 70.0, -3.25),
        delta_movement: DVec3::new(0.5, -0.25, 0.0),
        yaw: 90.0,
        pitch: -30.0,
        flags: play::PlayerPositionFlags::Y_ROT | play::PlayerPositionFlags::DELTA_X,
    };
    local(
        FixtureMode::FixtureReader,
        &[round(&packet, |r| {
            let teleport_id = r.read_varint()?;
            let position = r.read_dvec3()?;
            let delta_movement = r.read_dvec3()?;
            let yaw = r.read_f32()?;
            let pitch = r.read_f32()?;
            let bits = r.read_i32()?;
            let flags = play::PlayerPositionFlags::from_bits(bits)
                .ok_or(bad("fixture position flags", bits))?;
            Ok(play::PlayerPosition {
                teleport_id,
                position,
                delta_movement,
                yaw,
                pitch,
                flags,
            })
        })?],
    )
}
fn rotation_case() -> Case {
    use play_s2c_entities_motion::PlayerRotation;
    let packet = PlayerRotation {
        y_rot: 90.0,
        relative_y: true,
        x_rot: -45.0,
        relative_x: false,
    };
    local(
        FixtureMode::PacketDecoder,
        &[exact_round(&packet, PlayerRotation::decode_exact)?],
    )
}
fn recipe_add_case() -> Case {
    use play_s2c_recipes_tags::RecipeBookAddS2C as P;
    local(
        FixtureMode::LimitedBranch,
        &[
            round(&P::empty(true), P::decode_body)?,
            round(&P::empty(false), P::decode_body)?,
        ],
    )
}
fn recipe_remove_case() -> Case {
    use play_s2c_recipes_tags::RecipeBookRemoveS2C as P;
    local(
        FixtureMode::LimitedBranch,
        &[round(&P::empty(), P::decode_body)?],
    )
}
fn recipe_settings_case() -> Case {
    use play_s2c_recipes_tags::{RecipeBookFlags, RecipeBookSettings, RecipeBookSettingsS2C as P};
    let packet = P::new(RecipeBookSettings {
        crafting: RecipeBookFlags {
            open: true,
            filtering: false,
        },
        furnace: RecipeBookFlags {
            open: false,
            filtering: true,
        },
        blast_furnace: RecipeBookFlags {
            open: true,
            filtering: true,
        },
        smoker: RecipeBookFlags {
            open: false,
            filtering: false,
        },
    });
    local(
        FixtureMode::PacketDecoder,
        &[round(&packet, P::decode_body)?],
    )
}
fn remove_entities_case() -> Case {
    let packet = display::RemoveEntities {
        entity_ids: vec![1, 300, 902],
    };
    local(
        FixtureMode::FixtureReader,
        &[round(&packet, |r| {
            let n = bounded_count(r, 16)?;
            let mut entity_ids = Vec::with_capacity(n);
            for _ in 0..n {
                entity_ids.push(r.read_varint()?);
            }
            Ok(display::RemoveEntities { entity_ids })
        })?],
    )
}
fn remove_effect_case() -> Case {
    use play_s2c_combat_effects::RemoveMobEffectS2C as P;
    local(
        FixtureMode::PacketDecoder,
        &[round(
            &P {
                entity_id: 300,
                effect_id: 5,
            },
            P::decode,
        )?],
    )
}
fn reset_score_case() -> Case {
    use play_s2c_scoreboard_border::ResetScoreS2C as P;
    local(
        FixtureMode::PacketDecoder,
        &[
            round(
                &P {
                    owner: "fixture".into(),
                    objective_name: Some("score".into()),
                },
                P::decode_body,
            )?,
            round(
                &P {
                    owner: "fixture".into(),
                    objective_name: None,
                },
                P::decode_body,
            )?,
        ],
    )
}
fn pack_pop_case() -> Case {
    use hud_audio::ResourcePackPop as P;
    local(
        FixtureMode::PacketDecoder,
        &[
            round(
                &P {
                    id: Some(Uuid::from_u128(123)),
                },
                P::decode_body,
            )?,
            round(&P { id: None }, P::decode_body)?,
        ],
    )
}
fn pack_push_case() -> Case {
    let packet = play::PlayResourcePackPush::new(
        Uuid::from_u128(123),
        "https://example.invalid/pack.zip".into(),
        "0123456789012345678901234567890123456789".into(),
        true,
        Some(NbtTag::String("fixture".into())),
    );
    local(
        FixtureMode::FixtureReader,
        &[round(&packet, |r| {
            let uuid = r.read_uuid()?;
            let url = r.read_string(DEFAULT_MAX_STRING_CHARS)?;
            let hash = r.read_string(crate::packets::config::ResourcePackPush::MAX_HASH_CHARS)?;
            let forced = r.read_bool()?;
            let prompt = if r.read_bool()? {
                Some(NbtTag::decode_network(r)?)
            } else {
                None
            };
            Ok(play::PlayResourcePackPush::new(
                uuid, url, hash, forced, prompt,
            ))
        })?],
    )
}
fn post_effects_case() -> Case {
    use play_s2c_common_links::ClientboundPostEffects as P;
    let packet = P {
        effects: vec![fixture_id("fixture:first")?, fixture_id("fixture:second")?],
    };
    local(
        FixtureMode::PacketDecoder,
        &[round(&packet, P::decode_body)?],
    )
}
fn respawn_case() -> Case {
    let packet = play::Respawn {
        spawn_info: spawn_fixture()?,
        data_kept: 3,
    };
    local(
        FixtureMode::FixtureReader,
        &[round(&packet, |r| {
            Ok(play::Respawn {
                spawn_info: read_spawn(r)?,
                data_kept: r.read_u8()?,
            })
        })?],
    )
}
fn head_case() -> Case {
    use multiplayer::RotateHead as P;
    local(
        FixtureMode::PacketDecoder,
        &[round(
            &P {
                entity_id: 300,
                head_yaw: Angle(123),
            },
            P::decode_body,
        )?],
    )
}
fn section_case() -> Case {
    use play_ext::{LocalPos, SectionBlockChange, SectionBlocksUpdate, SectionPos};
    let packet = SectionBlocksUpdate {
        section_pos: SectionPos { x: -7, y: 3, z: 22 },
        changes: vec![
            SectionBlockChange {
                state_id: 300,
                local_pos: LocalPos { x: 1, y: 2, z: 3 },
            },
            SectionBlockChange {
                state_id: 1,
                local_pos: LocalPos { x: 15, y: 0, z: 12 },
            },
        ],
    };
    local(
        FixtureMode::PacketDecoder,
        &[exact_round(&packet, SectionBlocksUpdate::decode_payload)?],
    )
}
fn advancements_case() -> Case {
    use play_s2c_recipes_tags::SelectAdvancementsTabS2C as P;
    local(
        FixtureMode::PacketDecoder,
        &[
            round(
                &P {
                    tab: Some(fixture_id("fixture:tab")?),
                },
                P::decode_body,
            )?,
            round(&P { tab: None }, P::decode_body)?,
        ],
    )
}
fn server_data_case() -> Case {
    use play_s2c_common_links::ClientboundServerData as P;
    use play_s2c_items_trade_map::MapNameWire;
    let packet = P {
        motd: MapNameWire::literal("fixture").map_err(err)?,
        icon_bytes: Some(vec![1, 2]),
    };
    let no_icon = P {
        motd: MapNameWire::literal("fixture").map_err(err)?,
        icon_bytes: None,
    };
    local(
        FixtureMode::LimitedBranch,
        &[
            round(&packet, P::decode_body)?,
            round(&no_icon, P::decode_body)?,
        ],
    )
}
fn action_bar_case() -> Case {
    let packet = play::SetActionBarText {
        text: NbtTag::String("fixture".into()),
    };
    local(
        FixtureMode::FixtureReader,
        &[round(&packet, |r| {
            Ok(play::SetActionBarText {
                text: NbtTag::decode_network(r)?,
            })
        })?],
    )
}
fn border_center_case() -> Case {
    use play_ext::SetBorderCenter as P;
    local(
        FixtureMode::PacketDecoder,
        &[exact_round(&P { x: -12.5, z: 24.25 }, P::decode_payload)?],
    )
}
fn border_lerp_case() -> Case {
    use play_s2c_scoreboard_border::SetBorderLerpSizeS2C as P;
    local(
        FixtureMode::PacketDecoder,
        &[round(
            &P {
                old_size: 100.0,
                new_size: 40.0,
                lerp_time_ms: 3000,
            },
            P::decode_body,
        )?],
    )
}
fn border_size_case() -> Case {
    use play_ext::SetBorderSize as P;
    local(
        FixtureMode::PacketDecoder,
        &[exact_round(&P { diameter: 123.0 }, P::decode_payload)?],
    )
}
fn border_delay_case() -> Case {
    use play_s2c_scoreboard_border::SetBorderWarningDelayS2C as P;
    local(
        FixtureMode::PacketDecoder,
        &[round(&P { seconds: 300 }, P::decode_body)?],
    )
}
fn border_distance_case() -> Case {
    use play_s2c_scoreboard_border::SetBorderWarningDistanceS2C as P;
    local(
        FixtureMode::PacketDecoder,
        &[round(&P { blocks: 17 }, P::decode_body)?],
    )
}
fn camera_case() -> Case {
    use multiplayer::SetCamera as P;
    local(
        FixtureMode::PacketDecoder,
        &[round(
            &P {
                camera_entity_id: 300,
            },
            P::decode_body,
        )?],
    )
}

// The four Group-B motion entries are strict-gated. Separately exercise an
// actual positive packet in that same module, never counted among IDs 48..95.
fn exercise_motion_module_positive() -> Result<usize, String> {
    use play_s2c_entities_motion::SetEntityLink as P;
    if (GROUP_B_FIRST..=GROUP_B_LAST).contains(&P::PACKET_ID) {
        return Err("supplemental motion fixture unexpectedly in Group B".into());
    }
    let attached = P {
        source_id: 300,
        dest_id: 17,
    };
    let detached = P::detached(300);
    for packet in [attached, detached] {
        if exact_round(&packet, P::decode_exact)? != 8 {
            return Err("supplemental entity-link fixed-width fixture mismatch".into());
        }
    }
    Ok(2)
}

fn exercise_nested() -> Result<NestedEvidenceB, String> {
    use nested_codecs_verified_a as a;
    use nested_codecs_verified_b as b;
    // Actual unavailable provider: exercise exact refusal, not a synthetic
    // implementation pretending to be a trusted nested codec.
    let context = a::Context {
        protocol: crate::state::PROTOCOL_VERSION,
        connection: 1,
        generation: 1,
        registry_identity: 1,
        registry_epoch: 1,
        registry_revision: 1,
        auth_epoch: 1,
    };
    let a_refusals = [
        matches!(
            a::MerchantOfferWire::decode_exact(&[], context, &a::MissingCodec),
            Err(a::Error::MissingEvidence(a::Schema::MerchantOffer))
        ),
        matches!(
            a::MapDecorationWire::decode_exact(&[], context, &a::MissingCodec),
            Err(a::Error::MissingEvidence(a::Schema::MapDecoration))
        ),
        matches!(
            a::PositionMoveRotationWire::decode_exact(&[], context, &a::MissingCodec),
            Err(a::Error::MissingEvidence(a::Schema::PositionMoveRotation))
        ),
        matches!(
            a::ServerDataWire::decode_exact(&[], context, &a::MissingCodec),
            Err(a::Error::MissingEvidence(a::Schema::ServerData))
        ),
    ];
    if !a_refusals.iter().all(|v| *v) {
        return Err("nested A native evidence gate changed".into());
    }
    let levels = [
        a::Difficulty::Peaceful,
        a::Difficulty::Easy,
        a::Difficulty::Normal,
        a::Difficulty::Hard,
    ];
    for level in levels {
        if a::Difficulty::from_constructor_id(level.constructor_id())
            .map_err(|e| format!("{e:?}"))?
            != level
        {
            return Err("nested A constructor ID replay mismatch".into());
        }
    }
    if a::Difficulty::from_constructor_id(-1).is_ok() {
        return Err("nested A invalid constructor ID".into());
    }
    let physical = b::RecipeBookSettingsWire {
        slots: [
            b::RecipeBookTypeSettingsWire {
                first: true,
                second: false,
            },
            b::RecipeBookTypeSettingsWire {
                first: false,
                second: true,
            },
            b::RecipeBookTypeSettingsWire {
                first: true,
                second: true,
            },
            b::RecipeBookTypeSettingsWire {
                first: false,
                second: false,
            },
        ],
    };
    let mut bytes = BytesMut::new();
    physical.write(&mut bytes).map_err(err)?;
    let mut reader = PacketReader::new(&bytes);
    let read = b::RecipeBookSettingsWire::read_from(&mut reader).map_err(err)?;
    let mut replay = BytesMut::new();
    read.write(&mut replay).map_err(err)?;
    if !reader.is_empty()
        || read != physical
        || replay != bytes
        || bytes.as_ref() != [1, 0, 0, 1, 1, 1, 0, 0]
    {
        return Err("nested B physical boolean replay mismatch".into());
    }
    Ok(NestedEvidenceB {
        a_missing_evidence_refusals: a_refusals.len(),
        a_semantic_constructor_roundtrips: levels.len(),
        a_native_wire_roundtrip: false,
        b_physical_roundtrip_bytes: bytes.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn exact_descriptor_bijection_with_pinned_report() {
        assert_eq!(verify_play_s2c_group_b().unwrap(), GROUP_B_LEN);
        let report: Value = serde_json::from_str(include_str!(
            "../../../docs/PROTOCOL_26_3_VERIFY_REPORT.json"
        ))
        .unwrap();
        assert_eq!(report["expected_version"], "26.3");
        assert_eq!(report["expected_protocol"], crate::state::PROTOCOL_VERSION);
        let rows = report["rows"].as_array().unwrap();
        let selected: Vec<_> = rows
            .iter()
            .filter(|row| {
                row["state"] == "play"
                    && row["direction"] == "clientbound"
                    && row["id"].as_i64().is_some_and(|id| {
                        (i64::from(GROUP_B_FIRST)..=i64::from(GROUP_B_LAST)).contains(&id)
                    })
            })
            .collect();
        assert_eq!(selected.len(), GROUP_B_LEN);
        for descriptor in PLAY_S2C_GROUP_B {
            let matching: Vec<_> = selected
                .iter()
                .filter(|row| row["id"].as_i64() == Some(i64::from(descriptor.id)))
                .collect();
            assert_eq!(matching.len(), 1);
            assert_eq!(matching[0]["name"].as_str(), Some(descriptor.name));
            let rust = matching[0]["rust"].as_array().unwrap();
            let leaf = descriptor.type_name.rsplit("::").next().unwrap();
            assert!(
                rust.iter()
                    .any(|entry| entry["type"].as_str() == Some(leaf))
            );
        }
    }

    #[test]
    fn all_rows_run_actual_local_matrix_and_report_gaps() {
        let report = collect_play_s2c_group_b_matrix().unwrap();
        assert_eq!(report.rows.len(), GROUP_B_LEN);
        let failed: Vec<_> = report
            .rows
            .iter()
            .filter(|row| matches!(row.evidence, FixtureEvidence::Failed { .. }))
            .collect();
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(report.roundtrip_packets(), 48);
        assert_eq!(report.blocked_packets(), 0);
        assert_eq!(report.motion_module_outside_group_b_cases, 2);
        let hold = run_play_s2c_group_b_encode_matrix().unwrap_err();
        assert!(hold.contains("48/48") && hold.contains("0 blocked"));
    }

    #[test]
    fn distinct_existing_packet_body_goldens() {
        use multiplayer::MoveEntityRot;
        use play_s2c_common_links::{ClientboundLowDiskSpaceWarning, ClientboundPing};
        assert!(encode(&ClientboundLowDiskSpaceWarning).unwrap().is_empty());
        assert_eq!(
            &encode(&ClientboundPing { id: 0x0102_0304 }).unwrap()[..],
            &[1, 2, 3, 4]
        );
        assert_eq!(
            &encode(&MoveEntityRot {
                entity_id: 300,
                yaw: Angle(9),
                pitch: Angle(5),
                on_ground: true
            })
            .unwrap()[..],
            &[0xac, 2, 1, 9, 5]
        );
    }

    #[test]
    fn actual_strict_motion_does_not_promote_candidate() {
        let cases = [
            minecart_case().unwrap(),
            vehicle_case().unwrap(),
            look_case().unwrap(),
            rotation_case().unwrap(),
        ];
        for evidence in cases {
            assert!(matches!(
                evidence,
                FixtureEvidence::LocalRoundTrip {
                    mode: FixtureMode::PacketDecoder,
                    ..
                }
            ));
        }
    }

    #[test]
    fn actual_nested_b_physical_and_a_missing_evidence() {
        let nested = exercise_nested().unwrap();
        assert_eq!(nested.a_missing_evidence_refusals, 4);
        assert_eq!(nested.a_semantic_constructor_roundtrips, 4);
        assert!(!nested.a_native_wire_roundtrip);
        assert_eq!(nested.b_physical_roundtrip_bytes, 8);
    }

    #[test]
    fn nested_b_rejects_noncanonical_boolean_and_truncation() {
        use nested_codecs_verified_b::RecipeBookSettingsWire;
        assert!(
            RecipeBookSettingsWire::read_from(&mut PacketReader::new(&[1, 0, 0, 1, 1, 1, 0, 2]))
                .is_err()
        );
        assert!(
            RecipeBookSettingsWire::read_from(&mut PacketReader::new(&[1, 0, 0, 1, 1, 1, 0]))
                .is_err()
        );
    }
}
