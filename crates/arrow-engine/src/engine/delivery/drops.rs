//! Drop identity and viewer spatial membership owned by real entity receipts.

use std::collections::{BTreeMap, BTreeSet};
use arrow_game::types::{ChunkPos, ConnGen, EntityKey, PlayerId, Vec3d};
use arrow_protocol::{Angle, ProtocolError, packets::display::{AddEntity, RemoveEntities}};
use uuid::Uuid;
use crate::config::EngineConfig;
use crate::features::inventory::game_to_wire_stack;
use crate::net::InboxMetrics;
use crate::official::OfficialData;
use crate::publish::{PublishError, PublishReport, Recipient, RecipientRead, publish_drop_spawn, publish_entity_remove};
use crate::state::entity::EntityStore;
use super::{WireError, chunk_of, within_view, wire_pos};
use super::super::{EngineState, ingress::ConnectionLifecycle};

/// R342/R350: UUIDs are assigned at actual restore/entity receipt, while
/// view membership comes only from the actual spatial owner. No global drop
/// scan occurs during live viewer/receipt reconciliation.
#[derive(Default)]
pub(in crate::engine) struct DropVisibility {
    uuids: BTreeMap<EntityKey, Uuid>,
    // Sparse membership: only viewers with a nonempty set are stored.
    // This makes visible.is_empty() an exact constant-time witness.
    visible: BTreeMap<(PlayerId, ConnGen), BTreeSet<EntityKey>>,
    centers: BTreeMap<(PlayerId, ConnGen), ChunkPos>,
    isolated: BTreeSet<EntityKey>,
}

fn drop_radius(config: &EngineConfig) -> f64 {
    (f64::from(config.view_distance) * 16.0).min(crate::publish::VISIBILITY_RADIUS)
}

impl DropVisibility {
    /// Startup only, after the actual atomic drop-store restore.
    pub(in crate::engine) fn sync_live_identities(&mut self, entities: &EntityStore) {
        for drop in entities.iter() {
            self.uuids.entry(drop.key).or_insert_with(Uuid::new_v4);
        }
    }

    fn spawn(
        &mut self, entity: EntityKey, recipient: Recipient, owners: &mut DropWireOwners<'_>,
    ) -> Result<bool, WireError> {
        let drop = owners.state.entities.get(entity).ok_or(WireError::Unavailable("visible live drop"))?;
        let id = owners.official.entity_by_name("minecraft:item")
            .map(|id| i32::from(id.0)).ok_or(WireError::Unavailable("official item entity type"))?;
        let packet = AddEntity {
            entity_id: i32::try_from(entity.id.0).map_err(|_| WireError::Unavailable("drop wire ID"))?,
            entity_uuid: *self.uuids.entry(entity).or_insert_with(Uuid::new_v4),
            entity_type: id, position: wire_pos(drop.pos), velocity: wire_pos(drop.velocity),
            pitch: Angle::default(), yaw: Angle::default(), head_yaw: Angle::default(), data: 0,
        };
        let stack = game_to_wire_stack(Some(&drop.stack), owners.official)?;
        let report = {
            let (_, mut sink) = owners.connections.publish_owners(owners.metrics);
            publish_drop_spawn(&mut sink, &[recipient], &packet, &stack)
        };
        owners.retain_single(recipient, report)
    }

    fn remove_visible(
        &mut self, entity: EntityKey, recipient: Recipient, owners: &mut DropWireOwners<'_>,
    ) -> Result<bool, WireError> {
        let report = {
            let (_, mut sink) = owners.connections.publish_owners(owners.metrics);
            publish_entity_remove(&mut sink, &[recipient], &RemoveEntities {
                entity_ids: vec![i32::try_from(entity.id.0).map_err(|_| WireError::Unavailable("drop wire ID"))?],
            })
        };
        owners.retain_single(recipient, report)
    }

    fn desired_view(
        owners: &DropWireOwners<'_>, position: Vec3d, center: ChunkPos,
        isolated: &BTreeSet<EntityKey>, faults: &mut BTreeSet<EntityKey>,
    ) -> Result<BTreeSet<EntityKey>, WireError> {
        use crate::state::world::SpatialId;
        let query = owners.state.world.spatial().query_radius(position, drop_radius(owners.config))
            .map_err(|_| WireError::Unavailable("drop visibility spatial query"))?;
        let mut desired = BTreeSet::new();
        for entry in query.entries {
            let SpatialId::Entity(key) = entry.id else { continue; };
            if isolated.contains(&key) || faults.contains(&key) { continue; }
            let Some(drop) = owners.state.entities.get(key) else {
                faults.insert(key);
                continue;
            };
            let Ok(chunk) = chunk_of(drop.pos) else {
                faults.insert(key);
                continue;
            };
            if owners.state.world.chunk(chunk).is_none() {
                faults.insert(key);
                continue;
            }
            if within_view(center, chunk, owners.config.view_distance) { desired.insert(key); }
        }
        Ok(desired)
    }

    /// Called for true joins/chunk crossings only. Same chunk viewers keep
    /// their established membership until an actual entity receipt changes it.
    pub(in crate::engine) fn reconcile(
        &mut self, config: &EngineConfig, official: &OfficialData, state: &EngineState,
        connections: &mut ConnectionLifecycle, metrics: &mut InboxMetrics,
    ) -> Result<Vec<EntityKey>, WireError> {
        // EntityStore::is_empty is the existing drop-only index check.
        // A nonempty membership must still reach the ordinary despawn path;
        // already-retained critical frames belong to the outbound FIFO and
        // are flushed independently. Center cleanup happens once on entry
        // to an empty world, then steady idle reconciliations are O(1).
        if state.entities.is_empty() && self.visible.is_empty() {
            self.centers.clear();
            return Ok(Vec::new());
        }
        let mut faults = BTreeSet::new();
        let mut owners = DropWireOwners { config, official, state, connections, metrics };
        let viewers = state.players.iter().filter_map(|(id, player)|
            owners.connections.read_directory().recipient(id).map(|recipient| (recipient, player.position())))
            .collect::<Vec<_>>();
        self.centers.retain(|&(player, generation), _|
            owners.connections.read_directory().recipient(player).is_some_and(|r| r.conn_gen == generation));
        self.visible.retain(|&(player, generation), _|
            owners.connections.read_directory().recipient(player).is_some_and(|r| r.conn_gen == generation));
        for (recipient, position) in viewers {
            let center = match chunk_of(position) {
                Ok(center) => center,
                Err(error) => {
                    if let Some(&conn) = owners.connections.active_by_player.get(&recipient.player) {
                        tracing::warn!(?conn, %error, "drop viewer connection fault");
                        owners.connections.disconnected(conn);
                    }
                    continue;
                }
            };
            let viewer = (recipient.player, recipient.conn_gen);
            if self.centers.get(&viewer) == Some(&center) { continue; }
            let desired = Self::desired_view(&owners, position, center, &self.isolated, &mut faults)?;
            let mut current = self.visible.remove(&viewer).unwrap_or_default();
            let removed = current.difference(&desired).copied().collect::<Vec<_>>();
            let added = desired.difference(&current).copied().collect::<Vec<_>>();
            let mut live = true;
            for key in removed {
                match self.remove_visible(key, recipient, &mut owners) {
                    Ok(true) => { current.remove(&key); }
                    Ok(false) => { live = false; break; }
                    Err(error) => {
                        tracing::warn!(?key, %error, "drop wire removal isolated");
                        faults.insert(key);
                    }
                }
            }
            if live {
                for key in added {
                    if faults.contains(&key) { continue; }
                    match self.spawn(key, recipient, &mut owners) {
                        Ok(true) => { current.insert(key); }
                        Ok(false) => { live = false; break; }
                        Err(error) => {
                            tracing::warn!(?key, %error, "drop wire spawn isolated");
                            faults.insert(key);
                        }
                    }
                }
            }
            if live {
                self.centers.insert(viewer, center);
                if !current.is_empty() {
                    self.visible.insert(viewer, current);
                }
            }
        }
        self.isolated.extend(faults.iter().copied());
        Ok(faults.into_iter().collect())
    }

    /// Actual sealed-receipt entity key (spawn, stack change, movement,
    /// consume/despawn). Allocate once even with zero current viewers.
    pub(in crate::engine) fn entity_change(
        &mut self, entity: EntityKey, owners: &mut DropWireOwners<'_>,
    ) -> Result<(), WireError> {
        self.isolated.remove(&entity);
        let result = self.entity_change_inner(entity, owners);
        if result.is_err() { self.isolated.insert(entity); }
        result
    }

    fn entity_change_inner(
        &mut self, entity: EntityKey, owners: &mut DropWireOwners<'_>,
    ) -> Result<(), WireError> {
        use crate::state::world::SpatialId;
        let previous = self.visible.iter().filter_map(|(&viewer, set)| set.contains(&entity).then_some(viewer))
            .collect::<BTreeSet<_>>();
        let mut desired = BTreeSet::new();
        if let Some(drop) = owners.state.entities.get(entity) {
            self.uuids.entry(entity).or_insert_with(Uuid::new_v4);
            let chunk = chunk_of(drop.pos)?;
            if owners.state.world.chunk(chunk).is_none() {
                return Err(WireError::Unavailable("live drop outside loaded world"));
            }
            let query = owners.state.world.spatial().query_radius(drop.pos, drop_radius(owners.config))
                .map_err(|_| WireError::Unavailable("drop receipt spatial query"))?;
            for entry in query.entries {
                let SpatialId::Player(player) = entry.id else { continue; };
                let Some(recipient) = owners.connections.read_directory().recipient(player) else { continue; };
                let current = owners.state.players.get(player).ok_or(WireError::Unavailable("drop viewer owner"))?;
                if within_view(chunk_of(current.position())?, chunk, owners.config.view_distance) {
                    desired.insert((recipient.player, recipient.conn_gen));
                }
            }
        } else {
            self.uuids.remove(&entity);
        }
        for &viewer in previous.difference(&desired) {
            if let Some(recipient) = owners.connections.read_directory().recipient(viewer.0).filter(|r| r.conn_gen == viewer.1) {
                self.remove_visible(entity, recipient, owners)?;
            }
            if let std::collections::btree_map::Entry::Occupied(mut entry) = self.visible.entry(viewer) {
                entry.get_mut().remove(&entity);
                if entry.get().is_empty() {
                    entry.remove();
                }
            }
        }
        for &viewer in desired.difference(&previous) {
            if let Some(recipient) = owners.connections.read_directory().recipient(viewer.0).filter(|r| r.conn_gen == viewer.1)
                && self.spawn(entity, recipient, owners)?
            {
                self.visible.entry(viewer).or_default().insert(entity);
            }
        }
        // Existing viewers receive current metadata only, not a duplicate
        // spawn packet. A newly visible item already included its stack.
        if let Some(drop) = owners.state.entities.get(entity) {
            let recipients = previous.intersection(&desired).filter_map(|&(id, generation)|
                owners.connections.read_directory().recipient(id).filter(|r| r.conn_gen == generation)).collect::<Vec<_>>();
            let stack = game_to_wire_stack(Some(&drop.stack), owners.official)?;
            let id = i32::try_from(entity.id.0).map_err(|_| WireError::Unavailable("drop wire ID"))?;
            let report = {
                let (_, mut sink) = owners.connections.publish_owners(owners.metrics);
                crate::publish::publish_drop_update(&mut sink, &recipients, id, &stack)
            };
            match report {
                Ok(report) => { owners.retain(report); }
                // The grouped publisher encodes before any enqueue. A
                // failing profile must not suppress unrelated recipients.
                Err(PublishError::Protocol(ProtocolError::Compression(_) | ProtocolError::FrameTooLarge { .. })) => {
                    for recipient in recipients {
                        let result = {
                            let (_, mut sink) = owners.connections.publish_owners(owners.metrics);
                            crate::publish::publish_drop_update(&mut sink, &[recipient], id, &stack)
                        };
                        owners.retain_single(recipient, result)?;
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

pub(in crate::engine) struct DropWireOwners<'a> {
    pub(in crate::engine) config: &'a EngineConfig,
    pub(in crate::engine) official: &'a OfficialData,
    pub(in crate::engine) state: &'a EngineState,
    pub(in crate::engine) connections: &'a mut ConnectionLifecycle,
    pub(in crate::engine) metrics: &'a mut InboxMetrics,
}

impl DropWireOwners<'_> {
    fn retain_single(&mut self, recipient: Recipient, result: Result<PublishReport, PublishError>) -> Result<bool, WireError> {
        match result {
            Ok(report) => Ok(self.retain(report)),
            Err(error @ PublishError::Protocol(ProtocolError::Compression(_) | ProtocolError::FrameTooLarge { .. })) => {
                let _ = self.connections.isolate_publication::<(), _>(recipient, Err(error));
                Ok(false)
            }
            // Invalid entity data remains an entity fault at the caller.
            Err(error) => Err(error.into()),
        }
    }

    fn retain(&mut self, report: PublishReport) -> bool {
        let observed = self.connections.retain_publication(report, self.config.network.critical_cap);
        // The exact failed connection was already closed by outbound owner.
        observed.indeterminate_frames == 0 && observed.closed_connections == 0 && observed.stale_frames == 0
    }
}
