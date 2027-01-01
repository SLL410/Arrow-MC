//! Generation-fenced publication of actual nonzero container menus.
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use arrow_game::item::InventoryRead;
use arrow_game::types::ItemRead;
use arrow_game::types::{BlockEntityGen, BlockPos, BlockRead, ConnGen, GameMode, PlayerId};
use arrow_protocol::packets::inventory::NetworkNbt;
use arrow_protocol::{NbtCompound, NbtTag, PacketFramer, ProtocolError};
use thiserror::Error;

use crate::config::EngineConfig;
use crate::features::container::{
    discover_chest, read_furnace_timers, stored_container_from_world,
};
use crate::features::inventory::menu::{
    BoundMenuSession, ContainerMenuKind, MenuCoverage, MenuError, MenuSlots, OpenContainerMenu,
    build_container_close, build_container_set_content, build_furnace_data_packets,
    build_open_screen, within_reach,
};
use crate::net::{ConnId, DisconnectReason, InboxMetrics};
use crate::official::OfficialData;
use crate::publish::{OutboundFrame, Recipient};
use crate::state::world::WorldState;

use super::super::{ArrowEngine, EngineState, fault::EngineFault, ingress::ConnectionLifecycle};
use super::critical;

#[derive(Debug, Error)]
pub(in crate::engine) enum ContainerDeliveryError {
    #[error(transparent)]
    Menu(#[from] MenuError),
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    #[error("unsupported or changed block entity at {0:?}")]
    InvalidStorage(BlockPos),
    #[error("container frame group was not accepted for the current generation")]
    NotAccepted,
}

pub(in crate::engine) fn supported_container(
    world: &WorldState,
    official: &OfficialData,
    pos: BlockPos,
) -> bool {
    world
        .block_state(pos)
        .and_then(|state| official.block_id(state))
        .and_then(|id| official.block_name(id))
        .is_some_and(|name| {
            matches!(
                name,
                "minecraft:chest"
                    | "minecraft:trapped_chest"
                    | "minecraft:barrel"
                    | "minecraft:dispenser"
                    | "minecraft:dropper"
                    | "minecraft:furnace"
                    | "minecraft:blast_furnace"
                    | "minecraft:smoker"
                    | "minecraft:hopper"
            )
        })
}

/// Resolve actual physical identities and capacities from this loaded world.
/// Unresolved locks, loot and custom titles are not ordinary menu admission.
pub(in crate::engine) fn resolve_binding(
    world: &WorldState,
    official: &OfficialData,
    target: BlockPos,
) -> Result<BoundMenuSession, MenuError> {
    resolve_binding_for(world, official, target, false)
}

/// Obstruction is checked before closing any preceding menu or allocating
/// an action coordinate/viewer. Active menus retain their structural binding:
/// vanilla Container.stillValid checks BE identity/reach, not obstruction.
pub(in crate::engine) fn resolve_open_binding(
    world: &WorldState,
    official: &OfficialData,
    target: BlockPos,
) -> Result<BoundMenuSession, MenuError> {
    resolve_binding_for(world, official, target, true)
}

fn resolve_binding_for(
    world: &WorldState,
    official: &OfficialData,
    target: BlockPos,
    opening: bool,
) -> Result<BoundMenuSession, MenuError> {
    let incarnation = world.world_incarnation().ok_or(MenuError::InvalidLayout)?;
    let state = world.block_state(target).ok_or(MenuError::InvalidLayout)?;
    let name = official
        .block_id(state)
        .and_then(|id| official.block_name(id))
        .ok_or(MenuError::InvalidLayout)?;
    let (primary, secondary, kind) = match name {
        "minecraft:chest" | "minecraft:trapped_chest" => {
            let chest = discover_chest(world, official, target, &stored_container_from_world)
                .map_err(|_| MenuError::InvalidLayout)?;
            if opening
                && chest
                    .blocked_for_open(world, official)
                    .map_err(|_| MenuError::InvalidLayout)?
            {
                return Err(MenuError::InvalidLayout);
            }
            let other = chest.secondary_pos();
            let kind = if other.is_some() {
                ContainerMenuKind::DoubleChest54
            } else {
                ContainerMenuKind::Chest27
            };
            (chest.primary_pos(), other, kind)
        }
        "minecraft:barrel" => (target, None, ContainerMenuKind::Barrel27),
        "minecraft:dispenser" => (target, None, ContainerMenuKind::Dispenser9),
        "minecraft:dropper" => (target, None, ContainerMenuKind::Dropper9),
        "minecraft:furnace" => (target, None, ContainerMenuKind::Furnace3),
        "minecraft:blast_furnace" => (target, None, ContainerMenuKind::BlastFurnace3),
        "minecraft:smoker" => (target, None, ContainerMenuKind::Smoker3),
        "minecraft:hopper" => (target, None, ContainerMenuKind::Hopper5),
        _ => return Err(MenuError::InvalidLayout),
    };
    let physical = |pos, capacity| {
        let state = world.block_state(pos).ok_or(MenuError::InvalidLayout)?;
        let kind = official
            .block_entity_type_for_state(state)
            .and_then(|id| official.block_entity_type_name(id))
            .ok_or(MenuError::InvalidLayout)?;
        let be = world.block_entity(pos).ok_or(MenuError::InvalidLayout)?;
        let stored = stored_container_from_world(world, pos).ok_or(MenuError::InvalidLayout)?;
        if stored.kind != kind
            || stored.slots.capacity() != capacity
            || [
                "Lock",
                "lock",
                "LootTable",
                "loot_table",
                "LootTableSeed",
                "loot_table_seed",
                "CustomName",
                "custom_name",
            ]
            .iter()
            .any(|key| be.nbt.get(key).is_some())
        {
            return Err(MenuError::InvalidLayout);
        }
        Ok((pos, stored.generation))
    };
    let capacity = if secondary.is_some() {
        27
    } else {
        kind.slot_count()
    };
    Ok(BoundMenuSession {
        incarnation,
        primary: physical(primary, capacity)?,
        secondary: secondary.map(|pos| physical(pos, 27)).transpose()?,
        kind,
    })
}

pub(in crate::engine) fn current_menu_recipient(
    state: &EngineState,
    connections: &ConnectionLifecycle,
    player: PlayerId,
    generation: ConnGen,
) -> Option<(ConnId, Recipient)> {
    let &conn = connections.active_by_player.get(&player)?;
    let recipient = connections.ready_recipient(conn)?;
    let record = state.players.get(player)?;
    if recipient.conn_gen != generation
        || record.conn_gen() != generation
        || record.mode() == GameMode::Spectator
        || connections
            .endpoints
            .get(&conn)?
            .pending_teleport_id()
            .is_some()
    {
        return None;
    }
    Some((conn, recipient))
}

pub(in crate::engine) fn valid_binding(
    official: &OfficialData,
    state: &EngineState,
    connections: &ConnectionLifecycle,
    recipient: Recipient,
    bound: BoundMenuSession,
) -> bool {
    current_menu_recipient(state, connections, recipient.player, recipient.conn_gen)
        .is_some_and(|(_, own)| own == recipient)
        && state.players.get(recipient.player).is_some_and(|record| {
            within_reach(
                record.position(),
                bound.primary.0,
                bound.secondary.map(|other| other.0),
            )
        })
        && resolve_binding(&state.world, official, bound.primary.0)
            .is_ok_and(|current| current == bound)
}

fn current_coverage(
    state: &EngineState,
    recipient: Recipient,
    menu: OpenContainerMenu,
    bound: BoundMenuSession,
) -> Result<MenuCoverage, MenuError> {
    let record = state
        .players
        .get(recipient.player)
        .filter(|record| record.conn_gen() == recipient.conn_gen)
        .ok_or(MenuError::StaleConnection)?;
    let revision = |(pos, generation): (BlockPos, BlockEntityGen)| {
        stored_container_from_world(&state.world, pos)
            .filter(|stored| stored.generation == generation)
            .map(|stored| stored.container_rev)
            .ok_or(MenuError::InvalidLayout)
    };
    Ok(MenuCoverage {
        window_id: menu.window_id,
        inventory_rev: record.inventory().revision(),
        cursor_snapshot: record.cursor_item().cloned(),
        primary_be_rev: revision(bound.primary)?,
        secondary_be_rev: bound.secondary.map(revision).transpose()?,
    })
}

pub(in crate::engine) fn menu_content_covered(
    state: &EngineState,
    connections: &ConnectionLifecycle,
    recipient: Recipient,
) -> Result<bool, MenuError> {
    let (menu, bound) = connections
        .menus()
        .bound(recipient.player, recipient.conn_gen)
        .ok_or(MenuError::StaleMenu)?;
    let current = current_coverage(state, recipient, menu, bound)?;
    Ok(connections
        .menus()
        .coverage(recipient.player, recipient.conn_gen)
        == Some(&current))
}

fn framer(recipient: Recipient) -> PacketFramer {
    let mut framer = PacketFramer::new();
    framer.set_compression_threshold(recipient.compression_threshold);
    framer
}

fn title(kind: ContainerMenuKind) -> Result<NetworkNbt, ProtocolError> {
    // Exact ordinary-container titles in pinned MC 26.3 translations.
    let key = match kind {
        ContainerMenuKind::Chest27 => "container.chest",
        ContainerMenuKind::DoubleChest54 => "container.chestDouble",
        ContainerMenuKind::Barrel27 => "container.barrel",
        ContainerMenuKind::Dispenser9 => "container.dispenser",
        ContainerMenuKind::Dropper9 => "container.dropper",
        ContainerMenuKind::Furnace3 => "container.furnace",
        ContainerMenuKind::BlastFurnace3 => "container.blast_furnace",
        ContainerMenuKind::Smoker3 => "container.smoker",
        ContainerMenuKind::Hopper5 => "container.hopper",
    };
    NetworkNbt::from_nbt_tag(&NbtTag::Compound(
        NbtCompound::new().with("translate", NbtTag::String(key.to_owned())),
    ))
}

#[derive(Clone, Copy)]
pub(in crate::engine) enum MenuPublication {
    Open,
    Resync,
    ContentChanged,
    FurnaceData,
}

pub(in crate::engine) struct MenuDelivery<'a> {
    pub(in crate::engine) config: &'a EngineConfig,
    pub(in crate::engine) official: &'a OfficialData,
    pub(in crate::engine) state: &'a EngineState,
    pub(in crate::engine) connections: &'a mut ConnectionLifecycle,
    pub(in crate::engine) metrics: &'a mut InboxMetrics,
}

impl MenuDelivery<'_> {
    fn frames(
        &self,
        recipient: Recipient,
        menu: OpenContainerMenu,
        bound: BoundMenuSession,
        publication: MenuPublication,
    ) -> Result<Vec<OutboundFrame>, ContainerDeliveryError> {
        if !valid_binding(
            self.official,
            self.state,
            self.connections,
            recipient,
            bound,
        ) {
            return Err(MenuError::InvalidLayout.into());
        }
        let record = self
            .state
            .players
            .get(recipient.player)
            .ok_or(MenuError::StaleConnection)?;
        let primary = stored_container_from_world(&self.state.world, bound.primary.0)
            .ok_or(ContainerDeliveryError::InvalidStorage(bound.primary.0))?;
        let secondary = bound
            .secondary
            .map(|(pos, _)| {
                stored_container_from_world(&self.state.world, pos)
                    .ok_or(ContainerDeliveryError::InvalidStorage(pos))
            })
            .transpose()?;
        let framer = framer(recipient);
        let mut frames = Vec::new();
        if matches!(publication, MenuPublication::Open) {
            let open = build_open_screen(
                &menu,
                title(menu.kind)?,
                arrow_protocol::generated::registries::menu::by_name,
            )?;
            critical(&framer, &mut frames, &open)?;
        }
        if !matches!(publication, MenuPublication::FurnaceData) {
            let slots = MenuSlots {
                primary: primary.slots,
                secondary: secondary.map(|stored| stored.slots),
                player: record.inventory(),
            };
            let content =
                build_container_set_content(&menu, slots, record.cursor_item(), self.official)?;
            critical(&framer, &mut frames, &content)?;
        }
        if menu.kind.is_furnace() {
            let timers = read_furnace_timers(&self.state.world, self.official, menu.primary)
                .map_err(|_| ContainerDeliveryError::InvalidStorage(menu.primary))?;
            for packet in build_furnace_data_packets(&menu, &timers)? {
                critical(&framer, &mut frames, &packet)?;
            }
        }
        Ok(frames)
    }

    fn retain(
        &mut self,
        recipient: Recipient,
        frames: Vec<OutboundFrame>,
    ) -> Result<(), ContainerDeliveryError> {
        let count = frames.len();
        let observed = self.connections.publish_critical_frames(
            recipient,
            frames,
            self.metrics,
            self.config.network.critical_cap,
        );
        if observed.queued_frames + observed.retained_frames != count
            || observed.closed_connections != 0
            || observed.stale_frames != 0
            || observed.indeterminate_frames != 0
            || observed.closed_frames != 0
            || observed.visual_drops != 0
        {
            return Err(ContainerDeliveryError::NotAccepted);
        }
        Ok(())
    }

    /// Pre-encode the entire group, retain FIFO suffix using the actual
    /// connection owner, then advance the exact active menu state once.
    pub(in crate::engine) fn publish(
        &mut self,
        recipient: Recipient,
        publication: MenuPublication,
    ) -> Result<(), ContainerDeliveryError> {
        let (old, bound) = self
            .connections
            .menus()
            .bound(recipient.player, recipient.conn_gen)
            .ok_or(MenuError::StaleMenu)?;
        let mut projected = old;
        if matches!(publication, MenuPublication::ContentChanged) {
            projected.menu_state_id = (old.menu_state_id + 1) & 0x7fff;
        }
        let frames = self.frames(recipient, projected, bound, publication)?;
        let coverage = (!matches!(publication, MenuPublication::FurnaceData))
            .then(|| current_coverage(self.state, recipient, projected, bound))
            .transpose()?;
        self.retain(recipient, frames)?;
        if matches!(publication, MenuPublication::Open) {
            self.connections.invalidate_inventory_baseline(recipient);
        }
        if matches!(publication, MenuPublication::ContentChanged) {
            let bumped = self.connections.menus_mut().bump_state(
                &self.state.players,
                recipient.player,
                recipient.conn_gen,
                old.window_id,
                old.menu_state_id,
            )?;
            if bumped != projected {
                return Err(MenuError::StaleMenu.into());
            }
        }
        if let Some(coverage) = coverage {
            self.connections.menus_mut().record_coverage(
                recipient.player,
                recipient.conn_gen,
                coverage,
            )?;
        }
        Ok(())
    }

    pub(in crate::engine) fn close(
        &mut self,
        recipient: Recipient,
        menu: OpenContainerMenu,
    ) -> Result<(), ContainerDeliveryError> {
        let packet = build_container_close(&menu)?;
        let mut frames = Vec::with_capacity(1);
        critical(&framer(recipient), &mut frames, &packet)?;
        self.retain(recipient, frames)?;
        self.connections.invalidate_inventory_baseline(recipient);
        Ok(())
    }
}

impl ArrowEngine {
    pub(in crate::engine) fn menu_delivery(&mut self) -> MenuDelivery<'_> {
        MenuDelivery {
            config: &self.config,
            official: &self.official,
            state: &self.state,
            connections: &mut self.connections,
            metrics: self.inbox.metrics_mut(),
        }
    }

    pub(in crate::engine) fn publish_menu(
        &mut self,
        recipient: Recipient,
        publication: MenuPublication,
    ) {
        let result = self.menu_delivery().publish(recipient, publication);
        let _ = self.connections.isolate_publication(recipient, result);
    }

    /// Collect actual indexed viewers once for both halves.
    pub(in crate::engine) fn menu_viewers(
        &self,
        positions: impl IntoIterator<Item = BlockPos>,
    ) -> BTreeSet<(PlayerId, ConnGen, u8)> {
        positions
            .into_iter()
            .flat_map(|pos| self.connections.menus().viewers_of(pos))
            .collect()
    }
}

/// Project one verified physical slot to the bound menu's canonical ordering.
pub(in crate::engine) fn logical_slot(
    bound: BoundMenuSession,
    pos: BlockPos,
    generation: BlockEntityGen,
    index: usize,
) -> Option<usize> {
    let capacity = if bound.secondary.is_some() {
        27
    } else {
        bound.kind.slot_count()
    };
    if index >= capacity {
        return None;
    }
    if bound.primary == (pos, generation) {
        return Some(index);
    }
    (bound.secondary == Some((pos, generation))).then_some(27 + index)
}

impl ArrowEngine {
    pub(in crate::engine) fn publish_scheduled_container_changes(
        &mut self,
        incarnation: NonZeroU64,
        changes: &[super::super::container_tick::ContainerTickChange],
    ) -> Result<(), EngineFault> {
        if self.state.world.world_incarnation() != Some(incarnation) {
            // Never publish an earlier world's receipts to its replacement.
            return Ok(());
        }
        let mut viewers = BTreeMap::<(PlayerId, ConnGen, u8), Vec<_>>::new();
        for change in changes {
            if change.changed_slots.is_empty()
                && !change.furnace_data_changed
                && !change.block_state_changed
            {
                continue;
            }
            for viewer in self.connections.menus().viewers_of(change.pos) {
                viewers.entry(viewer).or_default().push(change);
            }
        }
        let tick = self.next_tick;
        for ((player, generation, window), physical) in viewers {
            let Some(recipient) = self.checked_menu_viewer(player, generation, window, tick)?
            else {
                continue;
            };
            let Some((_, bound)) = self.connections.menus().bound(player, generation) else {
                continue;
            };
            if bound.incarnation != incarnation {
                continue;
            }
            let mut slots = BTreeSet::new();
            let mut furnace_data = false;
            for change in physical {
                if bound.primary != (change.pos, change.generation)
                    && bound.secondary != Some((change.pos, change.generation))
                {
                    continue;
                }
                for &index in &change.changed_slots {
                    let index = logical_slot(bound, change.pos, change.generation, index)
                        .ok_or_else(|| {
                            EngineFault::InvariantFault(
                                "scheduled container slot witness outside bound layout".into(),
                            )
                        })?;
                    slots.insert(index);
                }
                furnace_data |= change.furnace_data_changed && bound.kind.is_furnace();
            }
            // Full authoritative content covers the entire tuple; a partial
            // slot packet cannot certify unrelated unseen inventory changes.
            let covered =
                menu_content_covered(&self.state, &self.connections, recipient).unwrap_or(false);
            if !covered && (!slots.is_empty() || furnace_data) {
                self.publish_menu(recipient, MenuPublication::ContentChanged);
            } else if furnace_data {
                self.publish_menu(recipient, MenuPublication::FurnaceData);
            }
        }
        Ok(())
    }
}

/// Frozen W6 receipt seam. Only a complete accepted postimage covers a
/// receipt; an invalid active binding is never redirected to window zero.
pub(in crate::engine) fn publish_active_menu_resync_for_owners(
    config: &EngineConfig,
    official: &OfficialData,
    state: &EngineState,
    connections: &mut ConnectionLifecycle,
    metrics: &mut InboxMetrics,
    player: PlayerId,
    generation: ConnGen,
) -> Result<bool, EngineFault> {
    if connections.menus().active(player, generation).is_none() {
        return Ok(false);
    }
    let Some(conn) = connections.menu_owner_conn(player, generation) else {
        let _ = connections.menus_mut().evict(player, generation);
        return Ok(true);
    };
    let Some(recipient) = connections.play_recipient(conn) else {
        connections.fault_disconnect(
            conn,
            DisconnectReason::Protocol("unusable active menu receipt connection".into()),
        );
        return Ok(true);
    };
    let valid = connections
        .menus()
        .bound(player, generation)
        .is_some_and(|(_, bound)| valid_binding(official, state, connections, recipient, bound));
    if !valid {
        connections.fault_disconnect(
            conn,
            DisconnectReason::Protocol("invalid active menu receipt; durable cursor return".into()),
        );
        return Ok(true);
    }
    if !menu_content_covered(state, connections, recipient).unwrap_or(false) {
        let result = MenuDelivery {
            config,
            official,
            state,
            connections: &mut *connections,
            metrics: &mut *metrics,
        }
        .publish(recipient, MenuPublication::ContentChanged);
        let _ = connections.isolate_publication(recipient, result);
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
