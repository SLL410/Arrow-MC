//! Composable test player state with one owner per player.

use std::collections::BTreeMap;

use crate::item::{ItemStack, SlotIndex};
use crate::movement::{MovementRead, WALKING_MAX_STEP_SQUARED};
use crate::types::{
    BlockPos, BlockStateId, ConnGen, GameMode, MobEffectId, PlayerId, PlayerRead, Rotation, Vec3d,
};

use super::inventory::MemoryInventory;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MemoryMiningSession {
    pub target: BlockPos,
    pub expected_state: BlockStateId,
    pub start_tick: u64,
    pub held_slot: SlotIndex,
    pub tool_epoch: u64,
    pub progress: f32,
    pub delayed: bool,
}

pub struct MemoryPlayer {
    pub conn_gen: ConnGen,
    pub position: Vec3d,
    pub rotation: Rotation,
    pub mode: GameMode,
    pub allow_flight: bool,
    pub flying: bool,
    pub on_ground: bool,
    pub max_single_step_squared: f64,
    pub inventory: MemoryInventory,
    pub cursor_item: Option<ItemStack>,
    pub effects: BTreeMap<MobEffectId, (u8, u32)>,
    pub mining_epoch: u64,
    pub mining_session: Option<MemoryMiningSession>,
}

impl MemoryPlayer {
    pub fn new(
        conn_gen: ConnGen,
        position: Vec3d,
        rotation: Rotation,
        mode: GameMode,
        allow_flight: bool,
    ) -> Self {
        Self {
            conn_gen,
            position,
            rotation,
            mode,
            allow_flight,
            flying: false,
            on_ground: false,
            max_single_step_squared: WALKING_MAX_STEP_SQUARED,
            inventory: MemoryInventory::new(),
            cursor_item: None,
            effects: BTreeMap::new(),
            mining_epoch: 0,
            mining_session: None,
        }
    }
    /// Copy only a player touched by this transaction, never the player map.
    pub(super) fn stage_copy(&self) -> Self {
        Self {
            conn_gen: self.conn_gen,
            position: self.position,
            rotation: self.rotation,
            mode: self.mode,
            allow_flight: self.allow_flight,
            flying: self.flying,
            on_ground: self.on_ground,
            max_single_step_squared: self.max_single_step_squared,
            inventory: self.inventory.stage_copy(),
            cursor_item: self.cursor_item.clone(),
            effects: self.effects.clone(),
            mining_epoch: self.mining_epoch,
            mining_session: self.mining_session,
        }
    }

    pub(super) fn same_state(&self, other: &Self) -> bool {
        self.conn_gen == other.conn_gen
            && self.position == other.position
            && self.rotation == other.rotation
            && self.mode == other.mode
            && self.allow_flight == other.allow_flight
            && self.flying == other.flying
            && self.on_ground == other.on_ground
            && self.max_single_step_squared.to_bits() == other.max_single_step_squared.to_bits()
            && self.inventory.same_state(&other.inventory)
            && self.cursor_item == other.cursor_item
            && self.effects == other.effects
            && self.mining_epoch == other.mining_epoch
            && self.mining_session == other.mining_session
    }
}

#[derive(Default)]
pub struct MemoryPlayers {
    players: BTreeMap<PlayerId, MemoryPlayer>,
}

impl MemoryPlayers {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, id: PlayerId, player: MemoryPlayer) -> Option<MemoryPlayer> {
        self.players.insert(id, player)
    }

    pub fn get(&self, id: PlayerId) -> Option<&MemoryPlayer> {
        self.players.get(&id)
    }

    pub fn get_mut(&mut self, id: PlayerId) -> Option<&mut MemoryPlayer> {
        self.players.get_mut(&id)
    }
}

impl PlayerRead for MemoryPlayers {
    fn player_position(&self, id: PlayerId) -> Option<Vec3d> {
        Some(self.get(id)?.position)
    }

    fn player_rotation(&self, id: PlayerId) -> Option<Rotation> {
        Some(self.get(id)?.rotation)
    }

    fn player_game_mode(&self, id: PlayerId) -> Option<GameMode> {
        Some(self.get(id)?.mode)
    }

    fn player_allow_flight(&self, id: PlayerId) -> Option<bool> {
        Some(self.get(id)?.allow_flight)
    }

    fn player_is_flying(&self, id: PlayerId) -> Option<bool> {
        Some(self.get(id)?.flying)
    }

    fn player_conn_gen(&self, id: PlayerId) -> Option<ConnGen> {
        Some(self.get(id)?.conn_gen)
    }
}

impl MovementRead for MemoryPlayers {
    fn max_single_step_squared(&self, player: PlayerId) -> Option<f64> {
        Some(self.get(player)?.max_single_step_squared)
    }
}
