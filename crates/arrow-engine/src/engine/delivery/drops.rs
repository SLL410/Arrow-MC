//! Drop identity and viewer spatial membership owned by real entity receipts.

use super::super::{EngineState, ingress::ConnectionLifecycle};
use super::{WireError, chunk_of, wire_pos, within_view};
use crate::config::EngineConfig;
use crate::features::inventory::game_to_wire_stack;
use crate::net::InboxMetrics;
use crate::official::OfficialData;
use crate::publish::{
    OutboundFrame, PublishError, PublishReport, Recipient, RecipientRead, publish_drop_motion,
    publish_drop_spawn, publish_entity_remove,
};
use crate::state::entity::{DropEntityRecord, EntityStore};
use arrow_game::types::{ChunkPos, ConnGen, EntityKey, PlayerId, Vec3d};
use arrow_protocol::{
    Angle, ProtocolError,
    packets::{
        display::{AddEntity, RemoveEntities, TeleportEntity},
        play::PlayerPositionFlags,
    },
};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

type MotionSnapshot = (Vec3d, Vec3d, bool);

fn motion_snapshot(drop: &DropEntityRecord) -> MotionSnapshot {
    (drop.pos, drop.velocity, drop.on_ground)
}

/// R342/R350: UUIDs are assigned at actual restore/entity receipt, while
/// view membership comes only from the actual spatial owner. No global drop
/// scan occurs during live viewer/receipt reconciliation.
#[derive(Default)]
pub(in crate::engine) struct DropVisibility {
    uuids: BTreeMap<EntityKey, Uuid>,
    // Sparse membership and accepted motion baseline per exact viewer and
    // EntityKey. A new viewer's spawn must not advance an older viewer's
    // baseline while an actual motion receipt is still pending.
    visible: BTreeMap<(PlayerId, ConnGen), BTreeMap<EntityKey, MotionSnapshot>>,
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
        &mut self,
        entity: EntityKey,
        recipient: Recipient,
        owners: &mut DropWireOwners<'_>,
    ) -> Result<Option<MotionSnapshot>, WireError> {
        let drop = owners
            .state
            .entities
            .get(entity)
            .ok_or(WireError::Unavailable("visible live drop"))?;
        let id = owners
            .official
            .entity_by_name("minecraft:item")
            .map(|id| i32::from(id.0))
            .ok_or(WireError::Unavailable("official item entity type"))?;
        let packet = AddEntity {
            entity_id: i32::try_from(entity.id.0)
                .map_err(|_| WireError::Unavailable("drop wire ID"))?,
            entity_uuid: *self.uuids.entry(entity).or_insert_with(Uuid::new_v4),
            entity_type: id,
            position: wire_pos(drop.pos),
            velocity: wire_pos(drop.velocity),
            pitch: Angle::default(),
            yaw: Angle::default(),
            head_yaw: Angle::default(),
            data: 0,
        };
        let stack = game_to_wire_stack(Some(&drop.stack), owners.official)?;
        // AddEntity carries actual position and velocity, not a ground bit.
        // Its accepted spawn establishes the current motion baseline; later
        // changes include the real ground result in the absolute packet.
        let motion = motion_snapshot(drop);
        let report = {
            let (_, mut sink) = owners.connections.publish_owners(owners.metrics);
            publish_drop_spawn(&mut sink, &[recipient], &packet, &stack)
        };
        Ok(owners.retain_single(recipient, report)?.then_some(motion))
    }

    fn remove_visible(
        &mut self,
        entity: EntityKey,
        recipient: Recipient,
        owners: &mut DropWireOwners<'_>,
    ) -> Result<bool, WireError> {
        let report = {
            let (_, mut sink) = owners.connections.publish_owners(owners.metrics);
            publish_entity_remove(
                &mut sink,
                &[recipient],
                &RemoveEntities {
                    entity_ids: vec![
                        i32::try_from(entity.id.0)
                            .map_err(|_| WireError::Unavailable("drop wire ID"))?,
                    ],
                },
            )
        };
        owners.retain_single(recipient, report)
    }

    fn desired_view(
        owners: &DropWireOwners<'_>,
        position: Vec3d,
        center: ChunkPos,
        isolated: &BTreeSet<EntityKey>,
        faults: &mut BTreeSet<EntityKey>,
    ) -> Result<BTreeSet<EntityKey>, WireError> {
        use crate::state::world::SpatialId;
        let query = owners
            .state
            .world
            .spatial()
            .query_radius(position, drop_radius(owners.config))
            .map_err(|_| WireError::Unavailable("drop visibility spatial query"))?;
        let mut desired = BTreeSet::new();
        for entry in query.entries {
            let SpatialId::Entity(key) = entry.id else {
                continue;
            };
            if isolated.contains(&key) || faults.contains(&key) {
                continue;
            }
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
            if within_view(center, chunk, owners.config.view_distance) {
                desired.insert(key);
            }
        }
        Ok(desired)
    }

    /// Called for true joins/chunk crossings only. Same chunk viewers keep
    /// their established membership until an actual entity receipt changes it.
    pub(in crate::engine) fn reconcile(
        &mut self,
        config: &EngineConfig,
        official: &OfficialData,
        state: &EngineState,
        connections: &mut ConnectionLifecycle,
        metrics: &mut InboxMetrics,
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
        let mut owners = DropWireOwners {
            config,
            official,
            state,
            connections,
            metrics,
        };
        let viewers = state
            .players
            .iter()
            .filter_map(|(id, player)| {
                owners
                    .connections
                    .read_directory()
                    .recipient(id)
                    .map(|recipient| (recipient, player.position()))
            })
            .collect::<Vec<_>>();
        self.centers.retain(|&(player, generation), _| {
            owners
                .connections
                .read_directory()
                .recipient(player)
                .is_some_and(|r| r.conn_gen == generation)
        });
        self.visible.retain(|&(player, generation), _| {
            owners
                .connections
                .read_directory()
                .recipient(player)
                .is_some_and(|r| r.conn_gen == generation)
        });
        for (recipient, position) in viewers {
            let center = match chunk_of(position) {
                Ok(center) => center,
                Err(error) => {
                    if let Some(&conn) = owners.connections.active_by_player.get(&recipient.player)
                    {
                        tracing::warn!(?conn, %error, "drop viewer connection fault");
                        owners.connections.disconnected(conn);
                    }
                    continue;
                }
            };
            let viewer = (recipient.player, recipient.conn_gen);
            if self.centers.get(&viewer) == Some(&center) {
                continue;
            }
            let desired =
                Self::desired_view(&owners, position, center, &self.isolated, &mut faults)?;
            let mut current = self.visible.remove(&viewer).unwrap_or_default();
            let removed = current
                .keys()
                .copied()
                .filter(|key| !desired.contains(key))
                .collect::<Vec<_>>();
            let added = desired
                .iter()
                .copied()
                .filter(|key| !current.contains_key(key))
                .collect::<Vec<_>>();
            let mut live = true;
            for key in removed {
                match self.remove_visible(key, recipient, &mut owners) {
                    Ok(true) => {
                        current.remove(&key);
                    }
                    Ok(false) => {
                        live = false;
                        break;
                    }
                    Err(error) => {
                        tracing::warn!(?key, %error, "drop wire removal isolated");
                        faults.insert(key);
                    }
                }
            }
            if live {
                for key in added {
                    if faults.contains(&key) {
                        continue;
                    }
                    match self.spawn(key, recipient, &mut owners) {
                        Ok(Some(motion)) => {
                            current.insert(key, motion);
                        }
                        Ok(None) => {
                            live = false;
                            break;
                        }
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
        &mut self,
        entity: EntityKey,
        owners: &mut DropWireOwners<'_>,
    ) -> Result<(), WireError> {
        self.isolated.remove(&entity);
        let result = self.entity_change_inner(entity, owners);
        if result.is_err() {
            self.isolated.insert(entity);
        }
        result
    }

    fn entity_change_inner(
        &mut self,
        entity: EntityKey,
        owners: &mut DropWireOwners<'_>,
    ) -> Result<(), WireError> {
        use crate::state::world::SpatialId;
        let previous = self
            .visible
            .iter()
            .filter_map(|(&viewer, set)| set.contains_key(&entity).then_some(viewer))
            .collect::<BTreeSet<_>>();
        let mut desired = BTreeSet::new();
        if let Some(drop) = owners.state.entities.get(entity) {
            self.uuids.entry(entity).or_insert_with(Uuid::new_v4);
            let chunk = chunk_of(drop.pos)?;
            if owners.state.world.chunk(chunk).is_none() {
                return Err(WireError::Unavailable("live drop outside loaded world"));
            }
            let query = owners
                .state
                .world
                .spatial()
                .query_radius(drop.pos, drop_radius(owners.config))
                .map_err(|_| WireError::Unavailable("drop receipt spatial query"))?;
            for entry in query.entries {
                let SpatialId::Player(player) = entry.id else {
                    continue;
                };
                let Some(recipient) = owners.connections.read_directory().recipient(player) else {
                    continue;
                };
                let current = owners
                    .state
                    .players
                    .get(player)
                    .ok_or(WireError::Unavailable("drop viewer owner"))?;
                if within_view(
                    chunk_of(current.position())?,
                    chunk,
                    owners.config.view_distance,
                ) {
                    desired.insert((recipient.player, recipient.conn_gen));
                }
            }
        } else {
            self.uuids.remove(&entity);
        }
        for &viewer in previous.difference(&desired) {
            if let Some(recipient) = owners
                .connections
                .read_directory()
                .recipient(viewer.0)
                .filter(|r| r.conn_gen == viewer.1)
            {
                self.remove_visible(entity, recipient, owners)?;
            }
            if let std::collections::btree_map::Entry::Occupied(mut entry) =
                self.visible.entry(viewer)
            {
                entry.get_mut().remove(&entity);
                if entry.get().is_empty() {
                    entry.remove();
                }
            }
        }
        for &viewer in desired.difference(&previous) {
            if let Some(recipient) = owners
                .connections
                .read_directory()
                .recipient(viewer.0)
                .filter(|r| r.conn_gen == viewer.1)
                && let Some(motion) = self.spawn(entity, recipient, owners)?
            {
                self.visible
                    .entry(viewer)
                    .or_default()
                    .insert(entity, motion);
            }
        }
        // A newly visible item already included its stack. Existing viewers
        // retain the generic metadata delivery and receive changed motion only
        // from the current committed postimage, never the candidate planner.
        if let Some(drop) = owners.state.entities.get(entity) {
            let recipients = previous
                .intersection(&desired)
                .filter_map(|&(id, generation)| {
                    owners
                        .connections
                        .read_directory()
                        .recipient(id)
                        .filter(|r| r.conn_gen == generation)
                })
                .collect::<Vec<_>>();
            let stack = game_to_wire_stack(Some(&drop.stack), owners.official)?;
            let id =
                i32::try_from(entity.id.0).map_err(|_| WireError::Unavailable("drop wire ID"))?;
            let motion = motion_snapshot(drop);
            let report = {
                let (_, mut sink) = owners.connections.publish_owners(owners.metrics);
                crate::publish::publish_drop_update(&mut sink, &recipients, id, &stack)
            };
            match report {
                Ok(report) => {
                    owners.retain(report);
                }
                // The grouped publisher encodes before any enqueue. A
                // failing profile must not suppress unrelated recipients.
                Err(PublishError::Protocol(
                    ProtocolError::Compression(_) | ProtocolError::FrameTooLarge { .. },
                )) => {
                    for &recipient in &recipients {
                        let result = {
                            let (_, mut sink) = owners.connections.publish_owners(owners.metrics);
                            crate::publish::publish_drop_update(&mut sink, &[recipient], id, &stack)
                        };
                        owners.retain_single(recipient, result)?;
                    }
                }
                Err(error) => return Err(error.into()),
            }
            // Metadata framing/retention can close a generation. Recheck the
            // directory before sending motion, and never advance a baseline
            // for a stale or unaccepted recipient.
            let moving = recipients
                .into_iter()
                .filter(|recipient| {
                    owners
                        .connections
                        .read_directory()
                        .recipient(recipient.player)
                        == Some(*recipient)
                        && self
                            .visible
                            .get(&(recipient.player, recipient.conn_gen))
                            .and_then(|set| set.get(&entity))
                            .is_some_and(|last| *last != motion)
                })
                .collect::<Vec<_>>();
            if !moving.is_empty() {
                let packet = TeleportEntity {
                    entity_id: id,
                    position: wire_pos(motion.0),
                    delta_movement: wire_pos(motion.1),
                    yaw: 0.0,
                    pitch: 0.0,
                    flags: PlayerPositionFlags::empty(),
                    on_ground: motion.2,
                };
                self.publish_motion(entity, motion, &packet, &moving, owners)?;
            }
        }
        Ok(())
    }

    fn record_motion(&mut self, entity: EntityKey, recipient: Recipient, motion: MotionSnapshot) {
        if let Some(last) = self
            .visible
            .get_mut(&(recipient.player, recipient.conn_gen))
            .and_then(|set| set.get_mut(&entity))
        {
            *last = motion;
        }
    }

    fn publish_motion(
        &mut self,
        entity: EntityKey,
        motion: MotionSnapshot,
        packet: &TeleportEntity,
        recipients: &[Recipient],
        owners: &mut DropWireOwners<'_>,
    ) -> Result<(), WireError> {
        let result = {
            let (_, mut sink) = owners.connections.publish_owners(owners.metrics);
            publish_drop_motion(&mut sink, recipients, packet)
        };
        match result {
            Ok(report) => {
                for recipient in owners.retain_motion_report(recipients, report)? {
                    self.record_motion(entity, recipient, motion);
                }
            }
            // All profiles were pre-encoded before enqueue. Only actual
            // profile errors permit a fresh single-recipient publication.
            Err(PublishError::Protocol(
                ProtocolError::Compression(_) | ProtocolError::FrameTooLarge { .. },
            )) => {
                for &recipient in recipients {
                    let result = {
                        let (_, mut sink) = owners.connections.publish_owners(owners.metrics);
                        publish_drop_motion(&mut sink, &[recipient], packet)
                    };
                    match result {
                        Ok(report) => {
                            for accepted in owners.retain_motion_report(&[recipient], report)? {
                                self.record_motion(entity, accepted, motion);
                            }
                        }
                        Err(error) => {
                            owners.retain_single(recipient, Err(error))?;
                        }
                    }
                }
            }
            Err(error) => return Err(error.into()),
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
    fn retain_single(
        &mut self,
        recipient: Recipient,
        result: Result<PublishReport, PublishError>,
    ) -> Result<bool, WireError> {
        match result {
            Ok(report) => Ok(self.retain(report)),
            Err(
                error @ PublishError::Protocol(
                    ProtocolError::Compression(_) | ProtocolError::FrameTooLarge { .. },
                ),
            ) => {
                let _ = self
                    .connections
                    .isolate_publication::<(), _>(recipient, Err(error));
                Ok(false)
            }
            // Invalid entity data remains an entity fault at the caller.
            Err(error) => Err(error.into()),
        }
    }

    /// The absolute motion publisher supplies exactly one critical frame per
    /// recipient. Its pending suffix identifies each unqueued exact generation;
    /// the complement is accepted. Retain each suffix through the real FIFO
    /// owner so failures never advance another viewer's motion baseline.
    fn retain_motion_report(
        &mut self,
        recipients: &[Recipient],
        report: PublishReport,
    ) -> Result<Vec<Recipient>, WireError> {
        let mut pending = BTreeSet::new();
        let valid = report.dropped_visual_frames == 0
            && report.unavailable.is_empty()
            && report.queued_frames.checked_add(report.pending.len()) == Some(recipients.len())
            && report.pending.iter().all(|delivery| {
                recipients
                    .binary_search_by_key(&delivery.recipient.player, |r| r.player)
                    .ok()
                    .is_some_and(|index| recipients[index] == delivery.recipient)
                    && matches!(delivery.frames.as_slice(), [OutboundFrame::Critical(_)])
                    && pending.insert((delivery.recipient.player, delivery.recipient.conn_gen))
            });
        if !valid {
            // Still transfer genuine pending work to its owner, but never
            // manufacture a successful baseline from inconsistent accounting.
            self.retain(report);
            return Err(WireError::Unavailable(
                "invalid drop motion publication accounting",
            ));
        }
        let mut accepted = recipients
            .iter()
            .copied()
            .filter(|r| !pending.contains(&(r.player, r.conn_gen)))
            .collect::<Vec<_>>();
        for delivery in report.pending {
            let recipient = delivery.recipient;
            let observed = self.connections.retain_publication(
                PublishReport {
                    pending: vec![delivery],
                    ..PublishReport::default()
                },
                self.config.network.critical_cap,
            );
            if observed.retained_frames == 1
                && observed.closed_frames == 0
                && observed.stale_frames == 0
                && observed.indeterminate_frames == 0
                && observed.closed_connections == 0
            {
                accepted.push(recipient);
            }
        }
        accepted.retain(|r| self.connections.read_directory().recipient(r.player) == Some(*r));
        Ok(accepted)
    }

    fn retain(&mut self, report: PublishReport) -> bool {
        let observed = self
            .connections
            .retain_publication(report, self.config.network.critical_cap);
        // The exact failed connection was already closed by outbound owner.
        observed.indeterminate_frames == 0
            && observed.closed_connections == 0
            && observed.stale_frames == 0
    }
}
