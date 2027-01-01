//! Initial Play frames from actual current player and per-chunk owners.

use std::collections::BTreeSet;

use super::super::ingress::{ConnectionLifecycle, InitialPlayCache, LifecyclePhase};
use super::super::world_wire::InitialChunkFrames;
use super::super::{EngineState, PRIMARY_WORLD};
use super::{ChunkView, DeliveryObservations, WireError, chunk_of};
use crate::config::EngineConfig;
use crate::features::inventory::{game_to_wire_stack, player_menu_wire_slot};
use crate::net::{ConnId, InboxMetrics, OutboundError};
use crate::official::OfficialData;
use crate::publish::{DeliveryStop, OutboundFrame, PendingDelivery, PublishReport, Recipient};
use crate::state::player::PlayerRecord;
use arrow_game::item::{InventoryRead, SlotIndex};
use arrow_game::types::{ChunkPos, ConnGen, GameMode, PlayerId, Vec3d};
use arrow_protocol::packets::{
    inventory::{ContainerSetContent, ItemStack as WireItemStack, SetHeldSlot},
    play::{
        ChunkBatchFinished, ChunkBatchStart, CommonPlayerSpawnInfo, GameEvent, PlayLogin,
        PlayerAbilities, PlayerAbilityFlags, PlayerPosition, PlayerPositionFlags,
        SetChunkCacheCenter,
    },
};
use arrow_protocol::{Identifier, PacketFramer, ProtocolState, TaggedPacket};
use glam::DVec3;
use sha2::{Digest, Sha256};

pub(in crate::engine) fn game_mode_id(mode: GameMode) -> u8 {
    match mode {
        GameMode::Survival => 0,
        GameMode::Creative => 1,
        GameMode::Adventure => 2,
        GameMode::Spectator => 3,
    }
}

pub(in crate::engine) fn wire_pos(pos: Vec3d) -> DVec3 {
    DVec3::new(pos.x, pos.y, pos.z)
}

pub(in crate::engine) fn inventory_content(
    current: &PlayerRecord,
    official: &OfficialData,
) -> Result<ContainerSetContent, WireError> {
    let mut items = vec![WireItemStack::Empty; 46];
    for index in 0..=40 {
        let slot = SlotIndex(index);
        if let Some(stack) = current.inventory().slot(slot) {
            // Armour/crafting is not in the frozen N2 menu owner; do not
            // silently erase a restored stack or send it to a wrong slot.
            let menu = player_menu_wire_slot(slot)
                .ok_or(WireError::Unavailable("unsupported persisted menu slot"))?;
            items[usize::try_from(menu)
                .map_err(|_| WireError::Unavailable("negative menu slot"))?] =
                game_to_wire_stack(Some(stack), official)?;
        }
    }
    Ok(ContainerSetContent {
        container_id: 0,
        state_id: current.menu_state_id(),
        items,
        carried_item: game_to_wire_stack(current.cursor_item(), official)?,
    })
}

pub(in crate::engine) fn position_packet(
    current: &PlayerRecord,
    teleport_id: i32,
) -> PlayerPosition {
    let rot = current.rotation();
    PlayerPosition {
        teleport_id,
        position: wire_pos(current.position()),
        delta_movement: DVec3::ZERO,
        yaw: rot.yaw,
        pitch: rot.pitch,
        flags: PlayerPositionFlags::empty(),
    }
}

fn abilities(current: &PlayerRecord) -> PlayerAbilities {
    let mut flags = PlayerAbilityFlags::empty();
    flags.set(
        PlayerAbilityFlags::INVULNERABLE,
        matches!(current.mode(), GameMode::Creative | GameMode::Spectator),
    );
    flags.set(
        PlayerAbilityFlags::CREATIVE_MODE,
        current.mode() == GameMode::Creative,
    );
    flags.set(PlayerAbilityFlags::ALLOW_FLYING, current.allow_flight());
    flags.set(PlayerAbilityFlags::FLYING, current.flying());
    PlayerAbilities {
        flags,
        ..PlayerAbilities::default()
    }
}

struct InitialFrameContext<'a> {
    compression: Option<usize>,
    teleport_id: i32,
    content: &'a ContainerSetContent,
    cache: &'a mut Option<InitialPlayCache>,
}

/// Lazily replace the sole owner-local entry only when the actual immutable
/// seed, wire view radius, or negotiated compression profile changes.
fn cached_initial_frames<'a>(
    cache: &'a mut Option<InitialPlayCache>,
    config: &EngineConfig,
    compression: Option<usize>,
) -> Result<&'a InitialPlayCache, WireError> {
    if cache.as_ref().is_none_or(|entry| {
        entry.world_seed != config.world_seed
            || entry.view_distance != config.view_distance
            || entry.compression != compression
    }) {
        let digest = Sha256::digest(config.world_seed.to_le_bytes());
        let hashed_seed = i64::from_le_bytes(
            digest[..8]
                .try_into()
                .map_err(|_| WireError::Unavailable("seed digest width"))?,
        );
        let mut framer = PacketFramer::new();
        framer.set_compression_threshold(compression);
        let radius = framer.encode_tagged(
            &arrow_protocol::packets::play_s2c_world_blocks::SetChunkCacheRadius {
                radius: i32::from(config.view_distance),
            },
        )?;
        let game_event = framer.encode_tagged(&GameEvent::start_waiting_for_chunks())?;
        let chunk_batch_start = framer.encode_tagged(&ChunkBatchStart)?;
        *cache = Some(InitialPlayCache {
            world_seed: config.world_seed,
            view_distance: config.view_distance,
            compression,
            hashed_seed,
            radius,
            game_event,
            chunk_batch_start,
        });
    }
    cache
        .as_ref()
        .ok_or(WireError::Unavailable("initial Play cache"))
}

fn initial_frames(
    config: &EngineConfig,
    official: &OfficialData,
    state: &EngineState,
    chunks: &InitialChunkFrames,
    current: &PlayerRecord,
    context: InitialFrameContext<'_>,
) -> Result<(Vec<TaggedPacket>, BTreeSet<ChunkPos>), WireError> {
    let InitialFrameContext {
        compression,
        teleport_id,
        content,
        cache,
    } = context;
    let dimension = Identifier::parse(PRIMARY_WORLD)?;
    let dimension_type = official
        .dimension_type_by_name(PRIMARY_WORLD)
        .ok_or(WireError::Unavailable("official overworld dimension type"))?;
    let cached = cached_initial_frames(cache, config, compression)?;
    let hashed_seed = cached.hashed_seed;
    let view = i32::from(config.view_distance);
    let login = PlayLogin {
        entity_id: i32::try_from(current.entity_id().0)
            .map_err(|_| WireError::Unavailable("wire entity ID outside i32"))?,
        is_hardcore: false,
        dimension_names: vec![dimension.clone()],
        max_players: i32::try_from(config.max_players)
            .map_err(|_| WireError::Unavailable("max players outside i32"))?,
        view_distance: view,
        simulation_distance: view,
        reduced_debug_info: false,
        enable_respawn_screen: true,
        do_limited_crafting: false,
        spawn_info: CommonPlayerSpawnInfo {
            dimension_type,
            dimension_name: dimension,
            hashed_seed,
            game_mode: game_mode_id(current.mode()),
            previous_game_mode: None,
            is_debug: false,
            is_flat: true,
            death_location: None,
            portal_cooldown: 0,
            sea_level: official.overworld_sea_level(),
        },
        online_mode: !config.offline_login,
        enforces_secure_chat: false,
    };
    let center = chunk_of(current.position())?;
    if chunks
        .tagged_frame_if_current(&state.world, center, compression)
        .is_none()
    {
        return Err(WireError::Unavailable("initial center chunk"));
    }
    let mut framer = PacketFramer::new();
    framer.set_compression_threshold(compression);
    let mut frames = vec![
        framer.encode_tagged(&login)?,
        framer.encode_tagged(&SetChunkCacheCenter {
            chunk_x: center.x,
            chunk_z: center.z,
        })?,
        cached.radius.clone(),
        framer.encode_tagged(&abilities(current))?,
        framer.encode_tagged(content)?,
        framer.encode_tagged(&SetHeldSlot {
            slot: i32::from(current.inventory().held_slot().0),
        })?,
        cached.game_event.clone(),
        cached.chunk_batch_start.clone(),
    ];
    let mut size = 0_i32;
    let mut visible = BTreeSet::new();
    // Send only the immediate feet-centered 3x3 before the teleport.
    // Keep the configured full wire view radius; delivery owns later rings.
    // The saturated square retains (x,z) order and exact membership.
    let initial_radius = i32::from(config.view_distance.min(1));
    for x in center.x.saturating_sub(initial_radius)..=center.x.saturating_add(initial_radius) {
        for z in center.z.saturating_sub(initial_radius)..=center.z.saturating_add(initial_radius) {
            let pos = ChunkPos { x, z };
            if let Some(packet) = chunks.tagged_frame_if_current(&state.world, pos, compression) {
                frames.push(packet.clone());
                size = size
                    .checked_add(1)
                    .ok_or(WireError::Unavailable("chunk batch size overflow"))?;
                visible.insert(pos);
            }
        }
    }
    frames.push(framer.encode_tagged(&ChunkBatchFinished { batch_size: size })?);
    // The client cannot acknowledge the actual teleport until it has
    // received all earlier ordered critical initial frames.
    frames.push(framer.encode_tagged(&position_packet(current, teleport_id))?);
    Ok((frames, visible))
}

#[derive(Default)]
pub(in crate::engine) struct InitialPlayDelivery {
    pub(in crate::engine) reports: Vec<DeliveryObservations>,
    pub(in crate::engine) faults: Vec<(ConnId, WireError)>,
}

impl ConnectionLifecycle {
    pub(in crate::engine) fn send_initial_play(
        &mut self,
        config: &EngineConfig,
        official: &OfficialData,
        state: &EngineState,
        chunks: &InitialChunkFrames,
        metrics: &mut InboxMetrics,
    ) -> InitialPlayDelivery {
        if self.initial_eligible.is_empty() {
            return InitialPlayDelivery::default();
        }
        // Same ConnId order as the former entries scan; only currently
        // eligible connections are visited. A send may retire an endpoint.
        let ids = self.initial_eligible.iter().copied().collect::<Vec<_>>();
        let mut delivery = InitialPlayDelivery::default();
        for conn in ids {
            if !self.awaiting_initial_play(conn) {
                self.initial_eligible.remove(&conn);
                continue;
            }
            match self.send_one_initial_play(conn, config, official, state, chunks, metrics) {
                Ok(Some(report)) => delivery.reports.push(report),
                Ok(None) => {}
                Err(error) => delivery.faults.push((conn, error)),
            }
        }
        delivery
    }

    #[expect(
        clippy::too_many_lines,
        reason = "existing exhaustive operation path, split at the next owner change"
    )]
    fn send_one_initial_play(
        &mut self,
        conn: ConnId,
        config: &EngineConfig,
        official: &OfficialData,
        state: &EngineState,
        chunks: &InitialChunkFrames,
        metrics: &mut InboxMetrics,
    ) -> Result<Option<DeliveryObservations>, WireError> {
        let entry = self
            .entries
            .get(&conn)
            .ok_or(WireError::Unavailable("initial connection"))?;
        let LifecyclePhase::ConfigComplete {
            session,
            initial_teleport: None,
            information,
        } = &entry.phase
        else {
            return Err(WireError::Unavailable("initial connection phase"));
        };
        if self.active_by_player.get(&session.player) != Some(&conn) {
            return Err(WireError::Unavailable(
                "initial connection generation owner",
            ));
        }
        if let Some(info) = information {
            tracing::trace!(
                client_view_distance = info.view_distance,
                "initial server view distance remains validated config"
            );
        }
        let player = state
            .players
            .get(session.player)
            .filter(|p| p.conn_gen() == session.generation)
            .ok_or(WireError::Unavailable("initial player generation"))?;
        let center = chunk_of(player.position())?;
        if state.world.chunk(center).is_none() {
            return Err(WireError::Unavailable("initial center chunk unloaded"));
        }
        if entry.compression != config.network.compression_threshold {
            return Err(WireError::Unavailable(
                "initial compression profile mismatch",
            ));
        }
        // A dirty center delays only this login; valid neighbors and other
        // connections remain serviceable. No teleport ID is reserved yet.
        if chunks
            .tagged_frame_if_current(&state.world, center, entry.compression)
            .is_none()
        {
            return Ok(None);
        }
        // Validate restored inventory before reserving a teleport or sending
        // any frame. A malformed/unsupported armor stack faults only this conn.
        let content = inventory_content(player, official)?;
        let recipient = Recipient {
            player: session.player,
            conn_gen: session.generation,
            compression_threshold: entry.compression,
            protocol_state: ProtocolState::Play,
        };
        let compression = entry.compression;
        let pending = self
            .pending_frames
            .get(&conn)
            .is_some_and(|p| !p.is_empty());
        let io = self
            .endpoints
            .get_mut(&conn)
            .ok_or(WireError::Unavailable("initial socket"))?;
        if io.compression_threshold() != compression {
            return Err(WireError::Unavailable(
                "initial socket compression mismatch",
            ));
        }
        let teleport = io
            .next_teleport_id()
            .ok_or(WireError::Unavailable("teleport ID exhausted"))?;
        let (frames, visible) = initial_frames(
            config,
            official,
            state,
            chunks,
            player,
            InitialFrameContext {
                compression,
                teleport_id: teleport,
                content: &content,
                cache: &mut self.initial_play_cache,
            },
        )?;
        let count = frames.len();
        let (accepted, reason) = if pending {
            // Same ordered raw suffix owner as ConnectionWrite: an older
            // retained prefix must not be overtaken by any initial frame.
            (0, Some(DeliveryStop::Backpressure))
        } else {
            let (accepted, error) = io.try_send_critical_batch(&frames, metrics);
            if accepted > count || error.is_none() != (accepted == count) {
                (0, Some(DeliveryStop::InvalidProgress))
            } else {
                (
                    accepted,
                    error.map(|error| match error {
                        OutboundError::CriticalFull(_) => DeliveryStop::Backpressure,
                        OutboundError::Closed => DeliveryStop::Closed,
                        OutboundError::VisualDropped => DeliveryStop::InvalidProgress,
                    }),
                )
            }
        };
        let observed = if let Some(reason) = reason {
            self.retain_publication(
                PublishReport {
                    queued_frames: accepted,
                    pending: vec![PendingDelivery {
                        recipient,
                        reason,
                        frames: frames
                            .into_iter()
                            .skip(accepted)
                            .map(|frame| OutboundFrame::Critical(frame.into_packet()))
                            .collect(),
                    }],
                    ..PublishReport::default()
                },
                config.network.critical_cap,
            )
        } else {
            DeliveryObservations {
                queued_frames: accepted,
                ..DeliveryObservations::default()
            }
        };
        if observed.closed_connections == 0
            && observed.stale_frames == 0
            && observed.indeterminate_frames == 0
        {
            if observed.queued_frames.checked_add(observed.retained_frames) != Some(count)
                || observed.visual_drops != 0
                || observed.closed_frames != 0
            {
                return Err(WireError::Unavailable(
                    "initial publication ownership mismatch",
                ));
            }
            let entry = self
                .entries
                .get_mut(&conn)
                .ok_or(WireError::Unavailable("initial connection retired"))?;
            let LifecyclePhase::ConfigComplete {
                session,
                initial_teleport,
                ..
            } = &mut entry.phase
            else {
                return Err(WireError::Unavailable("initial connection phase changed"));
            };
            if session.player != recipient.player
                || session.generation != recipient.conn_gen
                || initial_teleport.is_some()
                || entry.compression != compression
                || self.active_by_player.get(&recipient.player) != Some(&conn)
            {
                return Err(WireError::Unavailable(
                    "initial connection generation changed",
                ));
            }
            *initial_teleport = Some(teleport);
            self.initial_eligible.remove(&conn);
            self.chunk_views.insert(
                (recipient.player, recipient.conn_gen),
                ChunkView::initial(center, visible),
            );
            self.all_chunks_idle_proof = None;
            self.complete_initial_inventory(recipient, player, &observed, count);
        }
        Ok(Some(observed))
    }

    pub(in crate::engine) fn confirm_teleport(
        &mut self,
        conn: ConnId,
        teleport: i32,
    ) -> Option<(PlayerId, ConnGen)> {
        let entry = self.entries.get_mut(&conn)?;
        let io = self.endpoints.get_mut(&conn)?;
        match &entry.phase {
            LifecyclePhase::ConfigComplete {
                initial_teleport: Some(expected),
                ..
            } if *expected == teleport => {
                if self
                    .pending_frames
                    .get(&conn)
                    .is_some_and(|p| !p.is_empty())
                    || !io.confirm_teleport_ack(conn, teleport)
                {
                    return None;
                }
                self.initial_eligible.remove(&conn);
                let LifecyclePhase::ConfigComplete { session, .. } =
                    std::mem::replace(&mut entry.phase, LifecyclePhase::Closing)
                else {
                    return None;
                };
                let ready = (session.player, session.generation);
                entry.phase = LifecyclePhase::Ready(session);
                self.bump_ready_topology();
                Some(ready)
            }
            LifecyclePhase::Ready(_) => {
                let _confirmed = io.confirm_teleport_ack(conn, teleport);
                None
            }
            _ => None,
        }
    }
}
