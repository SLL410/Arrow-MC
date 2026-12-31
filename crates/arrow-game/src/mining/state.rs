use crate::item::SlotIndex;
use crate::types::{BlockPos, BlockStateId};

/// A player's single authoritative mining lifecycle. The engine stores the
/// value; rule functions only produce proposed transitions for the commit path.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum MiningState {
    #[default]
    Idle,
    Mining {
        target: BlockPos,
        expected_state: BlockStateId,
        progress: f32,
        start_tick: u64,
        held_slot: u8,
        tool_epoch: u64,
    },
    DelayedDestroy {
        target: BlockPos,
        expected_state: BlockStateId,
        start_tick: u64,
        held_slot: SlotIndex,
        tool_epoch: u64,
        progress: f32,
    },
    AwaitingCommit {
        target: BlockPos,
    },
}

impl MiningState {
    pub fn target(self) -> Option<BlockPos> {
        match self {
            Self::Idle => None,
            Self::Mining { target, .. }
            | Self::DelayedDestroy { target, .. }
            | Self::AwaitingCommit { target } => Some(target),
        }
    }
}

/// Read-only snapshot of the single owner and its compare-and-swap epoch.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MiningSession {
    pub state: MiningState,
    pub epoch: u64,
}
