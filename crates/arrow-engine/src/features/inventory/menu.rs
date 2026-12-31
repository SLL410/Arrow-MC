//! Single-owner menu sessions and pure packet construction. The engine must
//! still authorize block-entity generations, transactions, and publication.
use std::collections::BTreeMap;

use arrow_game::{
    container::FurnaceTickState,
    item::{InventoryBox, InventoryRead, ItemStack, SlotBox, SlotIndex},
    types::{BlockPos, ConnGen, PlayerId, Vec3d},
};
use arrow_protocol::packets::inventory::{
    ContainerCloseS2C, ContainerSetContent, ContainerSetData, ContainerSetSlot, NetworkNbt, OpenScreen,
};

use super::{ItemWireError, game_to_wire_stack};
use crate::{official::OfficialData, state::player::PlayerStore};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerMenuKind {
    Chest27,
    DoubleChest54,
    Furnace3,
    Hopper5,
}

impl ContainerMenuKind {
    pub fn slot_count(self) -> usize {
        match self {
            Self::Chest27 => 27, Self::DoubleChest54 => 54, Self::Furnace3 => 3, Self::Hopper5 => 5,
        }
    }

    pub fn menu_type_name(self) -> &'static str {
        match self {
            Self::Chest27 => "minecraft:generic_9x3",
            Self::DoubleChest54 => "minecraft:generic_9x6",
            Self::Furnace3 => "minecraft:furnace",
            Self::Hopper5 => "minecraft:hopper",
        }
    }

    pub fn total_slots(self) -> usize { self.slot_count() + 36 }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenContainerMenu {
    pub window_id: u8,
    /// Canonical RIGHT half first for a double chest, as resolved by its owner.
    pub primary: BlockPos,
    pub secondary: Option<BlockPos>,
    pub kind: ContainerMenuKind,
    pub menu_state_id: i32,
}

#[derive(Debug, thiserror::Error)]
pub enum MenuError {
    #[error("stale or disconnected player generation")]
    StaleConnection,
    #[error("stale window or menu state")]
    StaleMenu,
    #[error("invalid container layout or storage capacity")]
    InvalidLayout,
    #[error("container is out of reach")]
    OutOfReach,
    #[error("menu type is unavailable: {0}")]
    MissingMenuType(&'static str),
    #[error("invalid menu title NBT")]
    InvalidTitle,
    #[error("invalid menu slot")]
    InvalidSlot,
    #[error("invalid furnace data for this menu")]
    InvalidFurnaceData,
    #[error(transparent)]
    Wire(#[from] ItemWireError),
}

fn layout_valid(kind: ContainerMenuKind, primary: BlockPos, secondary: Option<BlockPos>) -> bool {
    match (kind, secondary) {
        (ContainerMenuKind::DoubleChest54, Some(other)) => {
            primary.y == other.y
                && u64::from(primary.x.abs_diff(other.x)) + u64::from(primary.z.abs_diff(other.z)) == 1
        }
        (ContainerMenuKind::DoubleChest54, None) | (_, Some(_)) => false,
        (_, None) => true,
    }
}

/// Frozen Arrow center-distance gate, not the complete vanilla eye-to-AABB
/// attribute rule. Both physical halves must be within reach for a double chest.
pub fn within_reach(player_pos: Vec3d, primary: BlockPos, secondary: Option<BlockPos>) -> bool {
    if !player_pos.is_finite() { return false; }
    let reachable = |pos: BlockPos| {
        let x = player_pos.x - (f64::from(pos.x) + 0.5);
        let y = player_pos.y - (f64::from(pos.y) + 0.5);
        let z = player_pos.z - (f64::from(pos.z) + 0.5);
        x * x + y * y + z * z <= 64.0
    };
    reachable(primary) && secondary.is_none_or(reachable)
}

impl OpenContainerMenu {
    fn validate(&self) -> Result<(), MenuError> {
        if !(1..=100).contains(&self.window_id) || !(0..=0x7fff).contains(&self.menu_state_id) {
            return Err(MenuError::StaleMenu);
        }
        if !layout_valid(self.kind, self.primary, self.secondary) {
            return Err(MenuError::InvalidLayout);
        }
        Ok(())
    }
}

#[derive(Default)]
struct ConnectionMenus {
    window_cursor: u8,
    state_cursor: i32,
    active: Option<OpenContainerMenu>,
}

/// Menu identity is owned here, not duplicated into container slots. The
/// lifecycle owner prunes on disconnect; downstream sends recheck ConnGen.
#[derive(Default)]
pub struct ContainerMenuTracker {
    connections: BTreeMap<(PlayerId, ConnGen), ConnectionMenus>,
}

fn current_player(players: &PlayerStore, player: PlayerId, generation: ConnGen) -> Result<&crate::state::player::PlayerRecord, MenuError> {
    players.get(player).filter(|record| record.conn_gen() == generation).ok_or(MenuError::StaleConnection)
}

impl ContainerMenuTracker {
    pub fn new() -> Self { Self::default() }

    /// Caller resolves and authorizes the real block/container before opening.
    /// An old connection cannot open or replace the current generation.
    pub fn open(
        &mut self, players: &PlayerStore, player: PlayerId, generation: ConnGen,
        primary: BlockPos, secondary: Option<BlockPos>, kind: ContainerMenuKind,
    ) -> Result<OpenContainerMenu, MenuError> {
        let record = current_player(players, player, generation)?;
        if !layout_valid(kind, primary, secondary) { return Err(MenuError::InvalidLayout); }
        if !within_reach(record.position(), primary, secondary) { return Err(MenuError::OutOfReach); }
        self.connections.retain(|&(id, owner_gen), _| id != player || owner_gen == generation);
        let state = self.connections.entry((player, generation)).or_default();
        state.window_cursor = state.window_cursor % 100 + 1;
        // Preserve the cursor across openings to avoid immediate stale state
        // collisions on the required cycling window ID. Protocol wraps at 15 bits.
        state.state_cursor = (state.state_cursor + 1) & 0x7fff;
        let menu = OpenContainerMenu {
            window_id: state.window_cursor, primary, secondary, kind, menu_state_id: state.state_cursor,
        };
        state.active = Some(menu);
        Ok(menu)
    }

    pub fn active(&self, player: PlayerId, generation: ConnGen) -> Option<&OpenContainerMenu> {
        self.connections.get(&(player, generation))?.active.as_ref()
    }

    /// Retain allocation cursors for this live connection after close.
    pub fn close(
        &mut self, players: &PlayerStore, player: PlayerId, generation: ConnGen, window_id: u8,
    ) -> Result<OpenContainerMenu, MenuError> {
        current_player(players, player, generation)?;
        let connection = self.connections.get_mut(&(player, generation)).ok_or(MenuError::StaleMenu)?;
        if connection.active.is_none_or(|menu| menu.window_id != window_id) {
            return Err(MenuError::StaleMenu);
        }
        connection.active.take().ok_or(MenuError::StaleMenu)
    }

    /// Only the successful mutation/publication owner calls this; the menu
    /// preimage is checked before changing the connection's state counter.
    pub fn bump_state(
        &mut self, players: &PlayerStore, player: PlayerId, generation: ConnGen,
        window_id: u8, expected_state_id: i32,
    ) -> Result<OpenContainerMenu, MenuError> {
        current_player(players, player, generation)?;
        let connection = self.connections.get_mut(&(player, generation)).ok_or(MenuError::StaleMenu)?;
        let menu = connection.active.as_mut().ok_or(MenuError::StaleMenu)?;
        if menu.window_id != window_id || menu.menu_state_id != expected_state_id {
            return Err(MenuError::StaleMenu);
        }
        connection.state_cursor = (connection.state_cursor + 1) & 0x7fff;
        menu.menu_state_id = connection.state_cursor;
        Ok(*menu)
    }

    /// Deterministic generation-bound candidates. The lifecycle owner prunes
    /// disconnects before publication; either chest half matches this menu.
    pub fn viewers_of(&self, pos: BlockPos) -> Vec<(PlayerId, ConnGen, u8)> {
        self.connections.iter().filter_map(|(&(player, generation), connection)| {
            let menu = connection.active?;
            (menu.primary == pos || menu.secondary == Some(pos)).then_some((player, generation, menu.window_id))
        }).collect()
    }

    pub fn prune_disconnected(&mut self, players: &PlayerStore) {
        self.connections.retain(|&(player, generation), _| current_player(players, player, generation).is_ok());
    }
}

/// Borrow the actual primary/secondary SlotBox and player inventory owner.
/// No shadow copies of game stacks or cursor state are kept by the tracker.
#[derive(Clone, Copy)]
pub struct MenuSlots<'a> {
    pub primary: &'a SlotBox,
    pub secondary: Option<&'a SlotBox>,
    pub player: &'a InventoryBox,
}

impl MenuSlots<'_> {
    fn validate(&self, menu: &OpenContainerMenu) -> Result<(), MenuError> {
        menu.validate()?;
        let capacity = match menu.kind {
            ContainerMenuKind::DoubleChest54 => {
                if self.secondary.is_none_or(|slots| slots.capacity() != 27 || std::ptr::eq(slots, self.primary)) {
                    return Err(MenuError::InvalidLayout);
                }
                27
            }
            other => {
                if self.secondary.is_some() { return Err(MenuError::InvalidLayout); }
                other.slot_count()
            }
        };
        if self.primary.capacity() != capacity { return Err(MenuError::InvalidLayout); }
        Ok(())
    }

    fn stack_at(&self, menu: &OpenContainerMenu, index: usize) -> Option<&ItemStack> {
        if index < self.primary.capacity() {
            self.primary.slot(index)
        } else if index < menu.kind.slot_count() {
            self.secondary?.slot(index - self.primary.capacity())
        } else {
            // AbstractContainerMenu.addStandardInventorySlots: 27 extended
            // storage slots followed by nine hotbar slots, not armor/offhand.
            let relative = index - menu.kind.slot_count();
            let internal = if relative < 27 { relative + 9 } else { relative - 27 };
            self.player.slot(SlotIndex(internal as u8))
        }
    }
}

/// Menu type is resolved from the authoritative pinned registry by name.
/// No startup registry provider is fabricated in this standalone slice.
pub fn build_open_screen(
    menu: &OpenContainerMenu, title: NetworkNbt,
    resolve_menu_type: impl FnOnce(&str) -> Option<i32>,
) -> Result<OpenScreen, MenuError> {
    menu.validate()?;
    let name = menu.kind.menu_type_name();
    let menu_type = resolve_menu_type(name).filter(|&id| id >= 0).ok_or(MenuError::MissingMenuType(name))?;
    if !matches!(title.root_type(), 8..=10) { return Err(MenuError::InvalidTitle); }
    Ok(OpenScreen { container_id: i32::from(menu.window_id), menu_type, title })
}

pub fn build_container_set_content(
    menu: &OpenContainerMenu, slots: MenuSlots<'_>, carried: Option<&ItemStack>, official: &OfficialData,
) -> Result<ContainerSetContent, MenuError> {
    slots.validate(menu)?;
    let items = (0..menu.kind.total_slots()).map(|index| game_to_wire_stack(slots.stack_at(menu, index), official))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ContainerSetContent {
        container_id: i32::from(menu.window_id), state_id: menu.menu_state_id,
        items, carried_item: game_to_wire_stack(carried, official)?,
    })
}

pub fn build_container_set_slot(
    menu: &OpenContainerMenu, slots: MenuSlots<'_>, index: usize, official: &OfficialData,
) -> Result<ContainerSetSlot, MenuError> {
    slots.validate(menu)?;
    if index >= menu.kind.total_slots() { return Err(MenuError::InvalidSlot); }
    Ok(ContainerSetSlot {
        container_id: i32::from(menu.window_id), state_id: menu.menu_state_id,
        slot: i16::try_from(index).map_err(|_| MenuError::InvalidSlot)?,
        item: game_to_wire_stack(slots.stack_at(menu, index), official)?,
    })
}

/// Exact ordinary furnace wire property order. No silent unsigned narrowing
/// if an unsupported value exceeds the protocol's signed short range.
pub fn build_furnace_data_packets(
    menu: &OpenContainerMenu, state: &FurnaceTickState,
) -> Result<[ContainerSetData; 4], MenuError> {
    menu.validate()?;
    if menu.kind != ContainerMenuKind::Furnace3 { return Err(MenuError::InvalidFurnaceData); }
    let raw = [state.timers.burn_ticks_left, state.timers.fuel_total, state.timers.cook_progress, state.cook_total];
    let [lit_time, lit_duration, progress, total] = raw.map(|value| i16::try_from(value).map_err(|_| MenuError::InvalidFurnaceData));
    let values = [lit_time?, lit_duration?, progress?, total?];
    Ok(std::array::from_fn(|property| ContainerSetData {
        container_id: i32::from(menu.window_id), property: property as i16, value: values[property],
    }))
}

pub fn build_container_close(menu: &OpenContainerMenu) -> Result<ContainerCloseS2C, MenuError> {
    menu.validate()?;
    Ok(ContainerCloseS2C { container_id: i32::from(menu.window_id) })
}
