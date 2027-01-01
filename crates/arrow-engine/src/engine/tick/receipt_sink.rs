//! Receipt-derived publication and dirty-state ownership at the actual dispatch boundary.

use arrow_game::change::{PublishHint, ResyncHint};
use arrow_game::item::SlotIndex;
use arrow_game::types::{BlockPos, BlockRead, ChunkPos, ConnGen, PlayerId};
use arrow_protocol::ProtocolError;

use crate::config::EngineConfig;
use crate::features::{
    flight::publish_current_abilities,
    movement::{MovementPublishError, publish_committed_movement},
};
use crate::flow::{NeighborDelivery, PostCommitSink, PublicationOrigin};
use crate::net::InboxMetrics;
use crate::official::OfficialData;
use crate::publish::{PublishError, PublishReport, Recipient, RecipientRead, VISIBILITY_RADIUS};
use crate::state::world::SpatialId;

use super::super::delivery::{chunk_of, inventory_content, within_view};
use super::super::ingress::ConnectionLifecycle;
use super::super::persistence::PersistenceQueue;
use super::super::{ArrowEngine, EngineFault, EngineState};

/// Dispatch receipt-derived work against the current authoritative owners.
/// Boolean acceptance means actual downstream ownership (including retained
/// bounded FIFO); no absence is silently converted into a saved player.
struct ReceiptSink<'a> {
    config: &'a EngineConfig,
    official: &'a OfficialData,
    state: &'a mut EngineState,
    connections: &'a mut ConnectionLifecycle,
    persistence: &'a mut PersistenceQueue,
    drop_visibility: &'a mut super::super::delivery::DropVisibility,
    metrics: &'a mut InboxMetrics,
    fault: Option<EngineFault>,
}

// A narrowed view of the actual directory recipient, used only after a
// grouped pre-encode failure. It never substitutes a different generation.
struct MovementRecipient(Recipient);

impl RecipientRead for MovementRecipient {
    fn recipient(&self, player: PlayerId) -> Option<Recipient> {
        (self.0.player == player).then_some(self.0)
    }
}

impl ReceiptSink<'_> {
    fn retain(&mut self, report: PublishReport) -> Result<(), EngineFault> {
        let observed = self
            .connections
            .retain_publication(report, self.config.network.critical_cap);
        if observed.indeterminate_frames != 0 {
            tracing::warn!(
                frames = observed.indeterminate_frames,
                "receipt publication connection isolated"
            );
        }
        Ok(())
    }

    fn publication(
        &mut self,
        origin: PublicationOrigin,
        generation: Option<ConnGen>,
        hint: &PublishHint,
    ) -> Result<(), EngineFault> {
        match hint {
            PublishHint::Resync(ResyncHint::PlayerInventory(player)) => {
                self.publication_inventory(generation, *player)
            }
            PublishHint::Resync(ResyncHint::PlayerPosition(player)) => {
                self.publication_position(origin, generation, *player)
            }
            PublishHint::Resync(ResyncHint::PlayerAbilities(player)) => {
                self.publication_abilities(generation, *player)
            }
            PublishHint::Resync(ResyncHint::Block(pos)) => self.publication_block(*pos),
            PublishHint::Entity(entity) => {
                self.persistence.mark_drops_dirty();
                if let Err(error) = self.drop_visibility.entity_change(
                    *entity,
                    &mut super::super::delivery::DropWireOwners {
                        config: self.config,
                        official: self.official,
                        state: self.state,
                        connections: self.connections,
                        metrics: self.metrics,
                    },
                ) {
                    self.connections.entity_isolations =
                        self.connections.entity_isolations.saturating_add(1);
                    tracing::warn!(?entity, %error, "isolated drop receipt projection");
                }
                Ok(())
            }
            PublishHint::Chunk(chunk) => {
                // Actual spawn hint from the sealed receipt. Regional item
                // visibility has been reconciled; aggregate drops need saving.
                if self.state.world.chunk(*chunk).is_none() {
                    self.connections.unloaded_chunk_hints_discarded = self
                        .connections
                        .unloaded_chunk_hints_discarded
                        .saturating_add(1);
                    tracing::warn!(?chunk, "discarded unloaded chunk publication hint");
                    return Ok(());
                }
                self.persistence.mark_drops_dirty();
                Ok(())
            }
            PublishHint::Resync(ResyncHint::Batch(_)) => Err(EngineFault::InvariantFault(
                "unflattened resync hint".into(),
            )),
        }
    }

    fn publication_inventory(
        &mut self,
        generation: Option<ConnGen>,
        player: PlayerId,
    ) -> Result<(), EngineFault> {
        use crate::features::inventory::{
            publish_current_cursor, publish_current_held_slot, publish_current_inventory_slot,
        };
        use crate::publish::publish_inventory_content;
        let Some(record) = self.state.players.get(player) else {
            return Ok(());
        };
        if generation != Some(record.conn_gen()) {
            return Ok(());
        }
        let generation = record.conn_gen();
        if super::super::delivery::container::publish_active_menu_resync_for_owners(
            self.config,
            self.official,
            self.state,
            self.connections,
            self.metrics,
            player,
            generation,
        )? {
            // Nonzero menus cover owner slots 0..35, not offhand 40.
            // Resolve again after menu publication: it may have closed
            // this exact generation rather than accepting its frames.
            let Some(recipient) = self
                .connections
                .read_directory()
                .recipient(player)
                .filter(|recipient| recipient.conn_gen == generation)
            else {
                return Ok(());
            };
            let report = {
                let (_, mut sink) = self.connections.publish_owners(self.metrics);
                publish_current_inventory_slot(
                    &self.state.players,
                    player,
                    generation,
                    recipient,
                    SlotIndex(40),
                    self.official,
                    &mut sink,
                )
            };
            // The existing retained FIFO keeps this behind any menu
            // suffix; isolate only the actual recipient on wire error.
            if let Some(report) = self.connections.isolate_publication(recipient, report) {
                self.retain(report)?;
            }
            return Ok(());
        }
        let Some(recipient) = self.connections.read_directory().recipient(player) else {
            return Ok(());
        };
        let content = inventory_content(record, self.official);
        let Some(content) = self.connections.isolate_publication(recipient, content) else {
            return Ok(());
        };
        let report = {
            let (_, mut sink) = self.connections.publish_owners(self.metrics);
            publish_inventory_content(&mut sink, &[recipient], &content)
        };
        let Some(report) = self.connections.isolate_publication(recipient, report) else {
            return Ok(());
        };
        self.retain(report)?;
        let report = {
            let (_, mut sink) = self.connections.publish_owners(self.metrics);
            publish_current_held_slot(
                &self.state.players,
                player,
                generation,
                recipient,
                &mut sink,
            )
        };
        let Some(report) = self.connections.isolate_publication(recipient, report) else {
            return Ok(());
        };
        self.retain(report)?;
        let report = {
            let (_, mut sink) = self.connections.publish_owners(self.metrics);
            publish_current_cursor(
                &self.state.players,
                player,
                generation,
                recipient,
                self.official,
                &mut sink,
            )
        };
        if let Some(report) = self.connections.isolate_publication(recipient, report) {
            self.retain(report)?;
        }
        Ok(())
    }

    fn publication_position(
        &mut self,
        origin: PublicationOrigin,
        generation: Option<ConnGen>,
        player: PlayerId,
    ) -> Result<(), EngineFault> {
        let Some(record) = self.state.players.get(player) else {
            return Ok(());
        };
        if generation != Some(record.conn_gen()) {
            return Ok(());
        }
        match origin {
            PublicationOrigin::Rejected => {
                if let Some(recipient) = self.connections.read_directory().recipient(player) {
                    let result = self.connections.correct_player_position(
                        player,
                        record.conn_gen(),
                        self.state,
                        self.metrics,
                        self.config.network.critical_cap,
                    );
                    let _ = self.connections.isolate_publication(recipient, result);
                }
                Ok(())
            }
            PublicationOrigin::Committed => {
                let report = {
                    let (read, mut sink) = self.connections.publish_owners(self.metrics);
                    publish_committed_movement(
                        player,
                        record.conn_gen(),
                        record,
                        self.state.world.spatial(),
                        &read,
                        &mut sink,
                    )
                };
                match report {
                    Ok(report) => self.retain(report),
                    Err(MovementPublishError::Publish(PublishError::Protocol(
                        ProtocolError::Compression(_) | ProtocolError::FrameTooLarge { .. },
                    ))) => {
                        // Grouped framing fails before any enqueue. Reuse the
                        // production movement publisher for each actual observer
                        // only on this exceptional path, with no frame replay.
                        let query = self
                            .state
                            .world
                            .spatial()
                            .query_radius(record.position(), VISIBILITY_RADIUS)
                            .map_err(|error| EngineFault::InvariantFault(format!("{error:?}")))?;
                        for entry in query.entries {
                            let SpatialId::Player(observer) = entry.id else {
                                continue;
                            };
                            if observer == player {
                                continue;
                            }
                            let Some(recipient) =
                                self.connections.read_directory().recipient(observer)
                            else {
                                continue;
                            };
                            let result = {
                                let record = self.state.players.get(player).ok_or_else(|| {
                                    EngineFault::InvariantFault(
                                        "movement subject missing from owner".into(),
                                    )
                                })?;
                                let (_, mut sink) = self.connections.publish_owners(self.metrics);
                                publish_committed_movement(
                                    player,
                                    record.conn_gen(),
                                    record,
                                    self.state.world.spatial(),
                                    &MovementRecipient(recipient),
                                    &mut sink,
                                )
                            };
                            match result {
                                Ok(report) => self.retain(report)?,
                                Err(
                                    error @ MovementPublishError::Publish(PublishError::Protocol(
                                        ProtocolError::Compression(_)
                                        | ProtocolError::FrameTooLarge { .. },
                                    )),
                                ) => {
                                    let _ = self
                                        .connections
                                        .isolate_publication::<(), _>(recipient, Err(error));
                                }
                                Err(error) => {
                                    return Err(EngineFault::InvariantFault(format!("{error:?}")));
                                }
                            }
                        }
                        Ok(())
                    }
                    // Invalid authoritative pose/ID, spatial lookup or
                    // recipient owner contract failures are not wire isolation.
                    Err(error) => Err(EngineFault::InvariantFault(format!("{error:?}"))),
                }
            }
        }
    }

    fn publication_abilities(
        &mut self,
        generation: Option<ConnGen>,
        player: PlayerId,
    ) -> Result<(), EngineFault> {
        let Some(record) = self.state.players.get(player) else {
            return Ok(());
        };
        if generation != Some(record.conn_gen()) {
            return Ok(());
        }
        let Some(recipient) = self.connections.read_directory().recipient(player) else {
            return Ok(());
        };
        let report = {
            let (_, mut sink) = self.connections.publish_owners(self.metrics);
            publish_current_abilities(player, record.conn_gen(), record, recipient, &mut sink)
        };
        if let Some(report) = self.connections.isolate_publication(recipient, report) {
            self.retain(report)?;
        }
        Ok(())
    }

    fn publication_block(&mut self, pos: BlockPos) -> Result<(), EngineFault> {
        use crate::publish::publish_block_update;
        use arrow_protocol::packets::play::BlockUpdate;
        let Some(state) = self.state.world.block_state(pos) else {
            self.connections.unloaded_block_hints_discarded = self
                .connections
                .unloaded_block_hints_discarded
                .saturating_add(1);
            return Ok(());
        };
        let mut recipients = Vec::new();
        let query = self
            .state
            .world
            .spatial()
            .query_chunk_square(pos.chunk_pos(), self.config.view_distance);
        for entry in query.entries {
            let SpatialId::Player(id) = entry.id else {
                continue;
            };
            let player = self.state.players.get(id).ok_or_else(|| {
                EngineFault::InvariantFault("block resync spatial player missing from owner".into())
            })?;
            if within_view(
                chunk_of(player.position())
                    .map_err(|e| EngineFault::InvariantFault(e.to_string()))?,
                pos.chunk_pos(),
                self.config.view_distance,
            ) && let Some(recipient) = self.connections.read_directory().recipient(id)
                && self
                    .connections
                    .block_corrections
                    .get(&(id, recipient.conn_gen, pos))
                    != Some(&state)
            {
                recipients.push(recipient);
            }
        }
        let packet = BlockUpdate {
            pos: arrow_protocol::BlockPos {
                x: pos.x,
                y: pos.y,
                z: pos.z,
            },
            block_state_id: i32::try_from(state.0)
                .map_err(|_| EngineFault::InvariantFault("block state outside i32".into()))?,
        };
        let report = {
            let (_, mut sink) = self.connections.publish_owners(self.metrics);
            publish_block_update(&mut sink, &recipients, &packet)
        };
        match report {
            Ok(report) => self.retain(report),
            // Grouped publication pre-encodes every profile before
            // enqueueing. Only a framing failure can be retried per
            // exact recipient here, without replaying any frame.
            Err(PublishError::Protocol(
                ProtocolError::Compression(_) | ProtocolError::FrameTooLarge { .. },
            )) => {
                for recipient in recipients {
                    let result = {
                        let (_, mut sink) = self.connections.publish_owners(self.metrics);
                        publish_block_update(&mut sink, &[recipient], &packet)
                    };
                    match result {
                        Err(
                            error @ PublishError::Protocol(
                                ProtocolError::Compression(_) | ProtocolError::FrameTooLarge { .. },
                            ),
                        ) => {
                            let _ = self
                                .connections
                                .isolate_publication::<(), _>(recipient, Err(error));
                        }
                        Ok(report) => self.retain(report)?,
                        Err(error) => return Err(EngineFault::InvariantFault(error.to_string())),
                    }
                }
                Ok(())
            }
            Err(error) => Err(EngineFault::InvariantFault(error.to_string())),
        }
    }

    fn fail(&mut self, message: EngineFault) {
        self.fault.get_or_insert(message);
    }
}

impl PostCommitSink for ReceiptSink<'_> {
    fn neighbor(&mut self, _pos: BlockPos) -> NeighborDelivery {
        // N2 does not execute block physics. W2's explicit no-rule disposal
        // is not counted as a completed neighbor update.
        NeighborDelivery::DiscardedNoRule
    }

    fn mark_chunk_dirty(&mut self, chunk: ChunkPos) -> bool {
        if self.state.world.chunk(chunk).is_none() {
            self.fail(EngineFault::InvariantFault(
                "dirty loaded chunk owner unavailable".into(),
            ));
            return false;
        }
        // W2 dispatcher supplies only actual terrain mutation chunks.
        // Coalesce the key now; clone its cumulative overlay at autosave.
        self.persistence.mark_chunk_dirty(chunk);
        true
    }

    fn mark_player_dirty(&mut self, player: PlayerId) -> bool {
        match self
            .persistence
            .mark_player_dirty(&mut self.state.players, player)
        {
            Ok(accepted) => accepted,
            Err(error) => {
                self.fail(EngineFault::InvariantFault(error.to_string()));
                false
            }
        }
    }

    fn publish_current(
        &mut self,
        origin: PublicationOrigin,
        generation: Option<ConnGen>,
        hint: &PublishHint,
    ) -> bool {
        match self.publication(origin, generation, hint) {
            Ok(()) => true,
            Err(error) => {
                self.fail(error);
                false
            }
        }
    }

    fn publish_committed_positions(
        &mut self,
        positions: &[(PlayerId, Option<ConnGen>)],
    ) -> Vec<bool> {
        if let Some(observed) = self.connections.try_publish_dense_movement(
            self.state,
            positions,
            self.metrics,
            self.config.network.critical_cap,
        ) {
            if observed.indeterminate_frames != 0 {
                tracing::warn!(
                    frames = observed.indeterminate_frames,
                    "receipt publication connection isolated"
                );
            }
            // Every valid move now has actual queued, retained, or explicit
            // closed-generation disposition; absent/stale hints are the
            // same acknowledged no-ops as the original per-hint sink.
            return vec![true; positions.len()];
        }
        // No new frame was submitted by the failed dense proof. Keep the
        // existing per-mover validation, grouped/per-observer codec fallback,
        // isolation and actual per-hint acceptance at this exact run.
        positions
            .iter()
            .map(|&(player, generation)| {
                self.publish_current(
                    PublicationOrigin::Committed,
                    generation,
                    &PublishHint::Resync(ResyncHint::PlayerPosition(player)),
                )
            })
            .collect()
    }
}

impl ArrowEngine {
    pub(in crate::engine) fn dispatch_receipts(&mut self) -> Result<usize, EngineFault> {
        let mut sink = ReceiptSink {
            config: &self.config,
            official: &self.official,
            state: &mut self.state,
            connections: &mut self.connections,
            persistence: &mut self.persistence,
            drop_visibility: &mut self.drop_visibility,
            metrics: self.inbox.metrics_mut(),
            fault: None,
        };
        let report = self
            .post_commit
            .dispatch(&mut sink, self.config.runtime.neighbor_dispatch_budget);
        sink.connections.block_corrections.clear();
        if let Some(error) = sink.fault {
            return Err(error);
        }
        if !report.uncertain_neighbors.is_empty() {
            return Err(EngineFault::InvariantFault(
                "neighbor delivery indeterminate".into(),
            ));
        }
        Ok(report.discarded_neighbors)
    }
}
