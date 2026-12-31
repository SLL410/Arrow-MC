//! Actual recipient directory, per-generation visibility and player-state publication.

use std::collections::BTreeMap;

use arrow_game::types::{ConnGen, GameMode, PlayerId};
use arrow_protocol::{Angle, PacketFramer, ProtocolState};
use arrow_protocol::packets::display::{AddEntity, RemoveEntities};
use glam::DVec3;
use uuid::Uuid;

use crate::config::EngineConfig;
use crate::net::{ConnId, DisconnectReason, InboxMetrics};
use crate::official::OfficialData;
use crate::publish::{Recipient, RecipientRead};

use super::super::EngineState;
use super::super::delivery::{WireError, critical, game_mode_id, wire_pos};
use super::super::ingress::{ConnectionEntry, ConnectionLifecycle, LifecyclePhase};

impl ConnectionLifecycle {
    /// A wire error for one actual recipient cannot close its replacement
    /// generation or abort the shared tick. The fault owner records it.
    pub(in crate::engine) fn isolate_publication<T, E: std::fmt::Debug>(
        &mut self, recipient: Recipient, result: Result<T, E>,
    ) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                if let Some(&conn) = self.active_by_player.get(&recipient.player)
                    && self.play_recipient(conn) == Some(recipient)
                {
                    self.fault_disconnect(conn, DisconnectReason::Protocol(format!("{error:?}")));
                }
                None
            }
        }
    }
}

/// Real player entity identity and profile visibility, separate from drop
/// UUID allocation. Both UUID and wire ID come from the PlayerRecord.
type SeenPlayer = (ConnGen, arrow_game::types::EntityId, Uuid);

#[derive(Default)]
pub(in crate::engine) struct PlayerVisibility {
    seen: BTreeMap<(PlayerId, ConnGen), BTreeMap<PlayerId, SeenPlayer>>,
}

impl PlayerVisibility {
    pub(in crate::engine) fn reconcile(
        &mut self, config: &EngineConfig, official: &OfficialData, state: &EngineState,
        connections: &mut ConnectionLifecycle, metrics: &mut InboxMetrics,
    ) -> Result<(), WireError> {
        use arrow_protocol::packets::multiplayer::{AddedPlayer, GameMode as WireMode, PlayerInfoEntry, PlayerInfoUpdate, PlayerInfoRemove};
        use crate::state::world::SpatialId;
        let entity_type = official.entity_by_name("minecraft:player")
            .map(|id| i32::from(id.0)).ok_or(WireError::Unavailable("official player entity type"))?;
        let viewers = state.players.iter().filter_map(|(id, record)|
            connections.read_directory().recipient(id).map(|r| (r, record.position()))).collect::<Vec<_>>();
        self.seen.retain(|&(id, conn_gen), _| connections.read_directory().recipient(id).is_some_and(|r| r.conn_gen == conn_gen));
        for (recipient, position) in viewers {
            let query = state.world.spatial().query_radius(position, crate::publish::VISIBILITY_RADIUS);
            let Some(query) = connections.isolate_publication(recipient, query) else { continue; };
            let mut wanted = BTreeMap::new();
            for entry in query.entries {
                let SpatialId::Player(id) = entry.id else { continue; };
                if id == recipient.player || connections.read_directory().recipient(id).is_none() { continue; }
                let record = state.players.get(id).ok_or(WireError::Unavailable("player visibility owner"))?;
                wanted.insert(id, (record.conn_gen(), record.entity_id(), record.uuid()));
            }
            let current = self.seen.entry((recipient.player, recipient.conn_gen)).or_default();
            let built = (|| -> Result<Vec<crate::publish::OutboundFrame>, WireError> {
                let mut framer = PacketFramer::new();
                framer.set_compression_threshold(recipient.compression_threshold);
                let mut frames = Vec::new();
                for (&id, &identity) in current.iter() {
                    if wanted.get(&id) != Some(&identity) {
                        critical(&framer, &mut frames, &RemoveEntities {
                            entity_ids: vec![i32::try_from(identity.1.0).map_err(|_| WireError::Unavailable("player wire ID"))?],
                        })?;
                        critical(&framer, &mut frames, &PlayerInfoRemove { ids: vec![identity.2] })?;
                    }
                }
                for (&id, &identity) in &wanted {
                    if current.get(&id) == Some(&identity) { continue; }
                    let player = state.players.get(id).ok_or(WireError::Unavailable("new visible player"))?;
                    let entry = PlayerInfoEntry {
                        id: player.uuid(),
                        add_player: Some(AddedPlayer { name: player.name().to_owned(), properties: Vec::new() }),
                        initialize_chat: Some(None),
                        game_mode: Some(match player.mode() {
                            GameMode::Survival => WireMode::Survival, GameMode::Creative => WireMode::Creative,
                            GameMode::Adventure => WireMode::Adventure, GameMode::Spectator => WireMode::Spectator,
                        }),
                        listed: Some(true), latency: None, display_name: None, list_order: None, show_hat: None,
                    };
                    critical(&framer, &mut frames, &PlayerInfoUpdate { actions: entry.actions(), entries: vec![entry] })?;
                    let rot = player.rotation();
                    critical(&framer, &mut frames, &AddEntity {
                        entity_id: i32::try_from(player.entity_id().0).map_err(|_| WireError::Unavailable("player wire ID"))?,
                        entity_uuid: player.uuid(), entity_type, position: wire_pos(player.position()),
                        velocity: DVec3::ZERO, pitch: Angle::from_degrees(rot.pitch),
                        yaw: Angle::from_degrees(rot.yaw), head_yaw: Angle::from_degrees(rot.yaw), data: 0,
                    })?;
                }
                Ok(frames)
            })();
            let frames = match built {
                Ok(frames) => frames,
                Err(error @ (WireError::Protocol(_) | WireError::Publish(_))) => {
                    let _ = connections.isolate_publication::<(), _>(recipient, Err(error));
                    continue;
                }
                Err(error) => return Err(error), // missing authoritative owner / wire ID
            };
            if !frames.is_empty() {
                let observed = connections.publish_critical_frames(recipient, frames, metrics, config.network.critical_cap);
                if observed.indeterminate_frames == 0 && observed.closed_connections == 0 && observed.stale_frames == 0 { *current = wanted; }
            }
        }
        Ok(())
    }
}





/// Last observed effect countdown and accepted wire observations, not a second owner.
/// State changes and expiry are planned/committed by the shared flow.
#[derive(Default)]
pub(in crate::engine) struct PlayerStateWire {
    by_viewer: BTreeMap<(PlayerId, ConnGen), PlayerWireState>,
}

struct PlayerWireState {
    mode: GameMode,
    effects: BTreeMap<arrow_game::types::MobEffectId, arrow_game::effects::ActiveEffect>,
}

impl PlayerStateWire {
    pub(in crate::engine) fn reconcile(
        &mut self, config: &EngineConfig, state: &EngineState,
        connections: &mut ConnectionLifecycle, metrics: &mut InboxMetrics,
    ) -> Result<(), WireError> {
        use arrow_protocol::packets::play::{GameEvent, GameEventKind};
        use arrow_protocol::packets::play_s2c_combat_effects::{EffectFlags, EffectTail, RemoveMobEffectS2C, UpdateMobEffectS2C};
        self.by_viewer.retain(|&(id, generation), _|
            connections.read_directory().recipient(id).is_some_and(|r| r.conn_gen == generation));
        for (id, player) in state.players.iter() {
            let Some(recipient) = connections.read_directory().recipient(id) else { continue; };
            let key = (id, player.conn_gen());
            let current = self.by_viewer.entry(key).or_insert_with(|| PlayerWireState {
                mode: player.mode(), effects: BTreeMap::new(),
            });
            let actual = player.effects().iter().map(|effect| (effect.effect, *effect)).collect::<BTreeMap<_,_>>();
            let built = (|| -> Result<Vec<crate::publish::OutboundFrame>, WireError> {
                let mut framer = PacketFramer::new();
                framer.set_compression_threshold(recipient.compression_threshold);
                let mut frames = Vec::new();
                if current.mode != player.mode() {
                    critical(&framer, &mut frames, &GameEvent {
                        event: GameEventKind::ChangeGameMode, value: f32::from(game_mode_id(player.mode())),
                    })?;
                }
                let entity_id = i32::try_from(player.entity_id().0).map_err(|_| WireError::Unavailable("effect wire entity ID"))?;
                for effect in current.effects.keys().filter(|effect| !actual.contains_key(effect)) {
                    critical(&framer, &mut frames, &RemoveMobEffectS2C {
                        entity_id, effect_id: i32::from(effect.0),
                    })?;
                }
                for (&id, effect) in &actual {
                    // Compare against the last observed duration, not merely
                    // the last packet: a genuine refresh after a countdown must
                    // be visible even if it is below the original wire duration.
                    if current.effects.get(&id).is_some_and(|previous|
                        previous.amplifier == effect.amplifier
                            && effect.remaining_ticks <= previous.remaining_ticks)
                    {
                        continue;
                    }
                    // N2 /effect supports target, duration, amplifier only.
                    // The default command effect is visible/nonambient with icon;
                    // custom flags/blending are outside the frozen state scope.
                    critical(&framer, &mut frames, &UpdateMobEffectS2C {
                        entity_id, effect_id: i32::from(id.0),
                        effect_amplifier: i32::from(effect.amplifier),
                        effect_duration_ticks: i32::try_from(effect.remaining_ticks)
                            .map_err(|_| WireError::Unavailable("effect duration outside wire i32"))?,
                        tail: EffectTail::new(EffectFlags { ambient: false, visible: true, show_icon: true, blend: false }),
                    })?;
                }
                Ok(frames)
            })();
            let Some(frames) = connections.isolate_publication(recipient, built) else { continue; };
            if !frames.is_empty() {
                let observed = connections.publish_critical_frames(recipient, frames, metrics, config.network.critical_cap);
                if observed.indeterminate_frames != 0 || observed.closed_connections != 0 || observed.stale_frames != 0 { continue; }
            }
            current.mode = player.mode();
            current.effects = actual;
        }
        Ok(())
    }
}

/// Borrow actual lifecycle metadata; no per-event recipient cache.
pub(in crate::engine) struct ConnectionRead<'a> {
    pub(in crate::engine) entries: &'a BTreeMap<ConnId, ConnectionEntry>,
    pub(in crate::engine) active: &'a BTreeMap<PlayerId, ConnId>,
}

impl RecipientRead for ConnectionRead<'_> {
    fn recipient(&self, player: PlayerId) -> Option<Recipient> {
        let entry = self.entries.get(self.active.get(&player)?)?;
        let LifecyclePhase::Ready(session) = &entry.phase else { return None };
        Some(Recipient {
            player,
            conn_gen: session.generation,
            compression_threshold: entry.compression,
            protocol_state: ProtocolState::Play,
        })
    }
}

impl crate::sdk::ConnDeliveryRead for ConnectionRead<'_> {
    fn flushed_system_chat_count(&self, player: PlayerId, generation: ConnGen) -> Option<u64> {
        let entry = self.entries.get(self.active.get(&player)?)?;
        if entry.phase.session()?.generation != generation { return None; }
        entry.delivery.flushed_system_chat_count(player, generation)
    }
}
