use super::{HeldToolDamage, MiningEnchantments};
use crate::item::SlotIndex;
use crate::types::{BlockPos, BlockStateId, ConnGen, GameMode, InventoryRev, PlayerId, Vec3d};

/// Ephemeral observations from the authoritative player, inventory and
/// connection owners, never fields decoded from a client packet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MiningActor {
    pub player: PlayerId,
    pub conn_gen: ConnGen,
    pub inventory_rev: InventoryRev,
    pub held_slot: SlotIndex,
    pub tool_epoch: u64,
    pub game_mode: GameMode,
    pub allow_flight: bool,
    pub eye: Vec3d,
    /// Effective permitted reach, including any protocol tolerance selected by
    /// the caller for this action.
    pub reach: f64,
}

/// Resolved immutable block/tool facts and current player attributes. The
/// caller obtains these from the official item data and the actual equipment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MiningSpeedInput {
    pub hardness: f32,
    pub tool_speed: f32,
    pub correct_for_drops: bool,
    pub mining_efficiency: f32,
    /// The applicable dig-speed amplifier (Haste / Conduit Power).
    pub haste_amp: Option<u8>,
    pub fatigue_amp: Option<u8>,
    pub block_break_speed: f32,
    pub submerged_mining_speed: f32,
    pub eyes_underwater: bool,
    pub on_ground: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DigStartInput {
    pub actor: MiningActor,
    pub target: BlockPos,
    pub block_state: BlockStateId,
    /// Resolved official air tag / isAir fact, not a packet assertion.
    pub block_is_air: bool,
    pub tick: u64,
    pub speed: MiningSpeedInput,
    /// Authoritative game-mode / world interaction permission, not a client flag.
    pub may_break: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DigTickInput {
    pub actor: MiningActor,
    pub target: BlockPos,
    pub block_state: BlockStateId,
    /// Resolved official air tag / isAir fact, not a packet assertion.
    pub block_is_air: bool,
    pub tick: u64,
    pub speed: MiningSpeedInput,
    pub may_break: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DigFinishInput {
    pub actor: MiningActor,
    pub target: BlockPos,
    pub block_state: BlockStateId,
    /// Resolved official air tag / isAir fact, not a packet assertion.
    pub block_is_air: bool,
    pub tick: u64,
    pub speed: MiningSpeedInput,
    pub may_break: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DigCancelInput {
    pub actor: MiningActor,
    pub target: BlockPos,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickedFace {
    Down,
    Up,
    North,
    South,
    West,
    East,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToolTransformInput {
    pub actor: MiningActor,
    pub target: BlockPos,
    pub block_state: BlockStateId,
    pub face: ClickedFace,
    pub may_use: bool,
}

/// Effective held-item facts resolved from the inventory/item owner and
/// immutable official component definitions before the pure calculation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MiningHarvestInput {
    pub damage: Option<HeldToolDamage>,
    pub enchantments: MiningEnchantments,
    pub held_item_is_armor: bool,
}
