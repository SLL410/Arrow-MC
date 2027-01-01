//! Real interactive container routes. Client predictions never become writes.
use std::collections::BTreeSet;

use arrow_game::change::StateOp;
use arrow_game::container::ChestSlot;
use arrow_game::types::{BlockEntityGen, BlockPos, ConnGen, PlayerId};
use arrow_protocol::packets::inventory::{ClickType, ContainerClickC2S, ContainerCloseC2S};
use arrow_protocol::packets::play::InteractionHand;

use crate::features::container::{
    ChestClick, ChestClickActor, plan_chest_click_tx, plan_furnace_click_tx, plan_hopper_click_tx,
    stored_container_from_world,
};
use crate::features::inventory::menu::{ContainerMenuKind, OpenContainerMenu};
use crate::features::mining::TransformCandidate;
use crate::flow::{FlowOutcome, FlowRunner};
use crate::net::{ConnId, DisconnectReason};
use crate::publish::Recipient;

use super::super::delivery::container::{
    MenuPublication, logical_slot, menu_content_covered, resolve_open_binding, valid_binding,
};
use super::super::{
    ArrowEngine,
    fault::{ActionFault, EngineFault},
};
use super::{EventFreeHooks, PacketOwners, actions::engine_action_fault};

fn packet_click(menu: OpenContainerMenu, packet: &ContainerClickC2S) -> Option<ChestClick> {
    if packet.container_id != i32::from(menu.window_id) || packet.state_id != menu.menu_state_id {
        return None;
    }
    let index = usize::try_from(packet.slot)
        .ok()
        .filter(|&index| index < menu.kind.total_slots())?;
    let slot = if index < menu.kind.slot_count() {
        ChestSlot::Chest(index)
    } else {
        let offset = index - menu.kind.slot_count();
        ChestSlot::Player(if offset < 27 { offset + 9 } else { offset - 27 })
    };
    match (packet.click_type, packet.button) {
        (ClickType::Pickup, button @ (0 | 1)) => Some(ChestClick::Pickup { slot, button }),
        (ClickType::QuickMove, 0) if !menu.kind.is_furnace() => {
            Some(ChestClick::QuickMove { source: slot })
        }
        _ => None,
    }
}

impl ArrowEngine {
    pub(super) fn open_container_menu(
        &mut self,
        conn: ConnId,
        recipient: Recipient,
        packet: TransformCandidate,
        tick: u64,
    ) -> Result<(), ActionFault> {
        if !self.persistence.arw_only() {
            return Err(ActionFault::input(
                "live container menus require ARW-only persistence",
            ));
        }
        if packet.hand != InteractionHand::MainHand
            || packet.world_border_hit
            || packet
                .cursor
                .iter()
                .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
        {
            return Err(ActionFault::input(
                "container interaction requires an ordinary valid main-hand hit",
            ));
        }
        let bound = resolve_open_binding(&self.state.world, &self.official, packet.target)
            .map_err(|error| ActionFault::input(error.to_string()))?;
        if !valid_binding(
            &self.official,
            &self.state,
            &self.connections,
            recipient,
            bound,
        ) {
            return Err(ActionFault::input(
                "container is unavailable or outside current menu reach",
            ));
        }
        if self
            .connections
            .menus()
            .active(recipient.player, recipient.conn_gen)
            .is_some()
        {
            self.close_menu_for_input(conn, recipient, tick)?;
        } else {
            // Preserve the per-actor action coordinate even when opening
            // did not require a cursor transaction.
            let _ = self.next_action_seed(recipient.player, tick)?;
        }
        if !valid_binding(
            &self.official,
            &self.state,
            &self.connections,
            recipient,
            bound,
        ) || !resolve_open_binding(&self.state.world, &self.official, packet.target)
            .is_ok_and(|current| current == bound)
        {
            return Err(ActionFault::input(
                "container changed before menu admission",
            ));
        }
        self.connections
            .menus_mut()
            .open_bound(
                &self.state.players,
                recipient.player,
                recipient.conn_gen,
                bound,
            )
            .map_err(|error| ActionFault::input(error.to_string()))?;
        let result = self
            .menu_delivery()
            .publish(recipient, MenuPublication::Open);
        result.map_err(|error| ActionFault::transport(conn, error))
    }

    fn resync_menu_rejection(
        &mut self,
        recipient: Recipient,
        reason: impl ToString,
    ) -> Result<(), ActionFault> {
        let publication =
            if menu_content_covered(&self.state, &self.connections, recipient).unwrap_or(false) {
                MenuPublication::Resync
            } else {
                MenuPublication::ContentChanged
            };
        self.publish_menu(recipient, publication);
        Err(ActionFault::input(reason.to_string()))
    }

    fn close_menu_for_input(
        &mut self,
        conn: ConnId,
        recipient: Recipient,
        tick: u64,
    ) -> Result<(), ActionFault> {
        match self.close_active_menu(conn, recipient, tick) {
            Err(fault @ ActionFault::InputReject { .. }) => {
                let valid = self
                    .connections
                    .menus()
                    .bound(recipient.player, recipient.conn_gen)
                    .is_some_and(|(_, bound)| {
                        valid_binding(
                            &self.official,
                            &self.state,
                            &self.connections,
                            recipient,
                            bound,
                        )
                    });
                if valid {
                    self.publish_menu(recipient, MenuPublication::Resync);
                } else {
                    self.connections.fault_disconnect(
                        conn,
                        DisconnectReason::Protocol("invalid menu cursor return retained".into()),
                    );
                }
                Err(fault)
            }
            result => result,
        }
    }

    /// Exact generation/window check, including close packets from a previous
    /// window; a delayed close cannot terminate its replacement.
    pub(super) fn container_close(
        &mut self,
        conn: ConnId,
        recipient: Recipient,
        packet: ContainerCloseC2S,
        tick: u64,
    ) -> Result<(), ActionFault> {
        let Some(menu) = self
            .connections
            .menus()
            .active(recipient.player, recipient.conn_gen)
        else {
            return Err(ActionFault::input("no active nonzero container menu"));
        };
        if packet.container_id != i32::from(menu.window_id) {
            return self.resync_menu_rejection(recipient, "stale container close window");
        }
        self.close_menu_for_input(conn, recipient, tick)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "existing exhaustive operation path, split at the next owner change"
    )]
    pub(super) fn container_click(
        &mut self,
        conn: ConnId,
        recipient: Recipient,
        packet: &ContainerClickC2S,
        tick: u64,
    ) -> Result<(), ActionFault> {
        let Some((menu, bound)) = self
            .connections
            .menus()
            .bound(recipient.player, recipient.conn_gen)
        else {
            return Err(ActionFault::input("missing live container binding"));
        };
        if !valid_binding(
            &self.official,
            &self.state,
            &self.connections,
            recipient,
            bound,
        ) {
            self.close_menu_for_input(conn, recipient, tick)?;
            return Err(ActionFault::input("invalid or unreachable bound menu"));
        }
        if !self.persistence.arw_only() {
            return self.resync_menu_rejection(
                recipient,
                "live container mutation requires ARW-only persistence",
            );
        }
        if !menu_content_covered(&self.state, &self.connections, recipient).unwrap_or(false) {
            // A prior non-menu mutation can occur earlier in the same input
            // FIFO. Send its actual postimage before accepting another click.
            self.publish_menu(recipient, MenuPublication::ContentChanged);
            return Err(ActionFault::input(
                "container postimage changed before click",
            ));
        }
        let Some(click) = packet_click(menu, packet) else {
            return self.resync_menu_rejection(recipient, "unsupported or stale menu click");
        };
        let actor = ChestClickActor {
            player: recipient.player,
            generation: recipient.conn_gen,
            primary: bound.primary,
            secondary: bound.secondary,
        };
        let plan = match menu.kind {
            ContainerMenuKind::Chest27
            | ContainerMenuKind::DoubleChest54
            | ContainerMenuKind::Barrel27
            | ContainerMenuKind::Dispenser9
            | ContainerMenuKind::Dropper9 => plan_chest_click_tx(
                &self.state.world,
                &self.official,
                &self.state.players,
                menu.primary,
                actor,
                click,
            ),
            ContainerMenuKind::Hopper5 => plan_hopper_click_tx(
                &self.state.world,
                &self.official,
                &self.state.players,
                menu.primary,
                actor,
                click,
            ),
            ContainerMenuKind::Furnace3
            | ContainerMenuKind::BlastFurnace3
            | ContainerMenuKind::Smoker3 => plan_furnace_click_tx(
                &self.state.world,
                &self.official,
                &self.state.players,
                menu.primary,
                actor,
                click,
            ),
        };
        // Exact writes, not the read-inclusive transaction footprint. Capture
        // real preimages before FlowRunner consumes the move-only plan.
        let candidates = plan
            .as_ref()
            .ok()
            .into_iter()
            .flat_map(|plan| plan.operations())
            .filter_map(|op| match op {
                StateOp::SetContainerSlot { pos, slot, .. } => Some((*pos, *slot)),
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        let before = candidates
            .into_iter()
            .filter_map(|(pos, slot)| {
                let stored = stored_container_from_world(&self.state.world, pos)?;
                Some((
                    pos,
                    slot,
                    stored.generation,
                    stored.slots.slot(slot).cloned(),
                ))
            })
            .collect::<Vec<_>>();
        let seed = self.next_action_seed(recipient.player, tick)?;
        let mut hooks = EventFreeHooks::default();
        let outcome = {
            let mut owners = PacketOwners {
                state: &mut self.state,
                dispatcher: &mut self.post_commit,
                official: &self.official,
                mining_tables: &self.mining_tables,
                command_metadata: &self.command_metadata,
                action_seed: seed,
                offline_login: self.config.offline_login,
            };
            FlowRunner::run(&mut owners.executor(), plan, &mut hooks)
        };
        if let Some(reason) = hooks.into_fault() {
            return Err(ActionFault::plugin("container event-free hook", reason));
        }
        match outcome {
            FlowOutcome::Applied(_) => {
                let changed = before
                    .into_iter()
                    .filter_map(|(pos, slot, generation, previous)| {
                        let stored = stored_container_from_world(&self.state.world, pos)?;
                        (stored.generation == generation
                            && stored.slots.slot(slot) != previous.as_ref())
                        .then_some((pos, generation, slot))
                    })
                    .collect::<Vec<_>>();
                let mut viewers = self.menu_viewers(changed.iter().map(|entry| entry.0));
                viewers.remove(&(recipient.player, recipient.conn_gen, menu.window_id));
                let publication = if menu_content_covered(&self.state, &self.connections, recipient)
                    .unwrap_or(false)
                {
                    MenuPublication::Resync
                } else {
                    MenuPublication::ContentChanged
                };
                self.publish_menu(recipient, publication);
                for (player, generation, window) in viewers {
                    self.publish_interactive_viewer((player, generation, window), &changed, tick)
                        .map_err(engine_action_fault)?;
                }
                Ok(())
            }
            FlowOutcome::Rejected(reject) => self.resync_menu_rejection(recipient, reject.message),
            FlowOutcome::Unchanged(_) => {
                self.publish_menu(recipient, MenuPublication::Resync);
                Ok(())
            }
            FlowOutcome::Scheduled(ticket) => {
                self.connections.fence_scheduled_final_save(
                    recipient.player,
                    recipient.conn_gen,
                    ticket.id(),
                );
                Err(ActionFault::transport(
                    conn,
                    format!(
                        "container click scheduled as ticket {}; no replay",
                        ticket.id()
                    ),
                ))
            }
            FlowOutcome::Indeterminate(ticket) => {
                self.connections.fault_disconnect(
                    conn,
                    DisconnectReason::Transport("indeterminate container click".into()),
                );
                Err(ActionFault::indeterminate(ticket.id(), &self.post_commit))
            }
        }
    }

    fn publish_interactive_viewer(
        &mut self,
        viewer: (PlayerId, ConnGen, u8),
        changed: &[(BlockPos, BlockEntityGen, usize)],
        tick: u64,
    ) -> Result<(), EngineFault> {
        let (player, generation, window) = viewer;
        if let Some(recipient) = self.checked_menu_viewer(player, generation, window, tick)?
            && let Some((_, bound)) = self.connections.menus().bound(player, generation)
        {
            let affected = changed
                .iter()
                .any(|&(pos, be_gen, index)| logical_slot(bound, pos, be_gen, index).is_some());
            if affected
                && !menu_content_covered(&self.state, &self.connections, recipient).unwrap_or(false)
            {
                self.publish_menu(recipient, MenuPublication::ContentChanged);
            }
        }
        Ok(())
    }

    /// Invalidations use the actual cursor-return owner. If that fails
    /// locally, isolate the exact connection and let final save retain cursor.
    pub(in crate::engine) fn checked_menu_viewer(
        &mut self,
        player: PlayerId,
        generation: ConnGen,
        window: u8,
        tick: u64,
    ) -> Result<Option<Recipient>, EngineFault> {
        let Some((menu, bound)) = self.connections.menus().bound(player, generation) else {
            return Ok(None);
        };
        if menu.window_id != window {
            return Ok(None);
        }
        let Some(conn) = self.connections.menu_owner_conn(player, generation) else {
            let _ = self.connections.menus_mut().evict(player, generation);
            return Ok(None);
        };
        let Some(recipient) = self.connections.play_recipient(conn) else {
            self.connections.fault_disconnect(
                conn,
                DisconnectReason::Protocol("unusable active menu connection".into()),
            );
            return Ok(None);
        };
        if valid_binding(
            &self.official,
            &self.state,
            &self.connections,
            recipient,
            bound,
        ) {
            return Ok(Some(recipient));
        }
        if let Err(fault) = self.close_active_menu(conn, recipient, tick) {
            if !matches!(
                &fault,
                ActionFault::ConnectionFault { .. } | ActionFault::InvariantFault(_)
            ) && self.connections.play_recipient(conn) == Some(recipient)
            {
                self.connections.fault_disconnect(
                    conn,
                    DisconnectReason::Protocol(
                        "invalid active menu; cursor retained by closing owner".into(),
                    ),
                );
            }
            self.dispose_action_fault(fault)?;
        }
        Ok(None)
    }

    pub(super) fn sweep_active_menus(&mut self, tick: u64) -> Result<(), EngineFault> {
        for (player, generation, window) in self.connections.menus().active_memberships() {
            let _ = self.checked_menu_viewer(player, generation, window, tick)?;
        }
        Ok(())
    }
}
