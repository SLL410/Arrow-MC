use serde::{Deserialize, Serialize};

use super::{
    BlockId, BlockPos, BlockStateId, ConnGen, GameMode, ItemId, PlayerId, Rotation, Vec3d,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolKind {
    Hand,
    Pickaxe,
    Axe,
    Shovel,
    Hoe,
    Sword,
    Shears,
}

/// Gold is not ordered above Netherite: it has wood-level harvest capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolTier {
    Wood,
    Stone,
    Copper,
    Iron,
    Diamond,
    Netherite,
    Gold,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolInfo {
    pub kind: ToolKind,
    /// None for tools without a material tier, such as shears.
    pub tier: Option<ToolTier>,
    pub speed: f32,
}

/// A pure read from the sole world-state owner. Missing/unloaded is not air.
pub trait BlockRead {
    fn block_state(&self, pos: BlockPos) -> Option<BlockStateId>;
}

/// Narrow immutable access to player state. None denotes an unavailable player.
pub trait PlayerRead {
    fn player_position(&self, id: PlayerId) -> Option<Vec3d>;
    fn player_rotation(&self, id: PlayerId) -> Option<Rotation>;
    fn player_game_mode(&self, id: PlayerId) -> Option<GameMode>;
    fn player_allow_flight(&self, id: PlayerId) -> Option<bool>;
    fn player_is_flying(&self, id: PlayerId) -> Option<bool>;
    fn player_conn_gen(&self, id: PlayerId) -> Option<ConnGen>;
}

/// Immutable official-data read view; no game-state mutation or direct asset access.
pub trait ItemRead {
    fn tool_info(&self, item: ItemId) -> Option<ToolInfo>;
    /// None for an unknown item.
    fn max_stack_size(&self, item: ItemId) -> Option<u16>;
    /// None for a non-damageable or unknown item.
    fn max_damage(&self, item: ItemId) -> Option<u32>;
    fn block_id(&self, state: BlockStateId) -> Option<BlockId>;
    fn block_hardness(&self, state: BlockStateId) -> Option<f32>;
    /// For a known block, None means no preferred tool.
    fn block_preferred_tool(&self, state: BlockStateId) -> Option<ToolKind>;
    /// For a known block, None means no minimum tier.
    fn block_required_tier(&self, state: BlockStateId) -> Option<ToolTier>;
}

/// Out-of-band metered reads for scaling measurement. The explicit mutable
/// borrow accounts for attempted lookups without mutating the read-only owner.
pub struct CountingBlockRead<'a, B: BlockRead + ?Sized> {
    inner: &'a B,
    lookups: usize,
}

impl<'a, B: BlockRead + ?Sized> CountingBlockRead<'a, B> {
    pub fn new(inner: &'a B) -> Self {
        Self { inner, lookups: 0 }
    }

    pub fn block_state(&mut self, pos: BlockPos) -> Option<BlockStateId> {
        self.lookups = self
            .lookups
            .checked_add(1)
            .expect("lookup counter exhausted");
        self.inner.block_state(pos)
    }

    pub fn lookups(&self) -> usize {
        self.lookups
    }
}
