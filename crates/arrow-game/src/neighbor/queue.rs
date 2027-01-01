use super::{NeighborPumpConfig, NeighborUpdate};
use std::collections::VecDeque;

/// No admission error partially appends work. Updates are Copy, and batch
/// callers retain the borrowed slice, so rejected work can be reconciled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeighborEnqueueError {
    Full,
    DepthCapped,
    Allocation,
    /// The engine's existing grant ledger or isolation fence is not sound.
    ReservationFault,
}

/// The pure FIFO owner for explicitly addressed work. The constructor does
/// not preallocate the (possibly large) configured logical capacity.
pub struct NeighborQueue {
    config: NeighborPumpConfig,
    pending: VecDeque<NeighborUpdate>,
    depth_capped: u64,
}

impl NeighborQueue {
    pub fn new(config: NeighborPumpConfig) -> Self {
        Self {
            config,
            pending: VecDeque::new(),
            depth_capped: 0,
        }
    }

    pub fn config(&self) -> NeighborPumpConfig {
        self.config
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn depth_capped(&self) -> u64 {
        self.depth_capped
    }

    pub fn enqueue(&mut self, update: NeighborUpdate) -> Result<(), NeighborEnqueueError> {
        self.enqueue_batch(&[update])
    }

    pub fn enqueue_batch(
        &mut self,
        updates: &[NeighborUpdate],
    ) -> Result<(), NeighborEnqueueError> {
        Self::enqueue_bounded(
            &mut self.pending,
            0,
            &self.config,
            updates,
            &mut self.depth_capped,
        )
    }

    /// Shared admission rule for a private FIFO owned by the tick dispatcher.
    /// Reserved slots remain allocated for already-granted commits. A lowered
    /// logical capacity restricts new admissions but never removes pending work.
    pub fn enqueue_bounded(
        pending: &mut VecDeque<NeighborUpdate>,
        reserved: usize,
        config: &NeighborPumpConfig,
        updates: &[NeighborUpdate],
        depth_capped: &mut u64,
    ) -> Result<(), NeighborEnqueueError> {
        if updates.is_empty() {
            return Ok(());
        }
        let capped = updates
            .iter()
            .filter(|update| update.depth > config.max_depth)
            .count();
        if capped != 0 {
            *depth_capped = depth_capped.saturating_add(capped as u64);
            return Err(NeighborEnqueueError::DepthCapped);
        }
        let additional = reserved
            .checked_add(updates.len())
            .ok_or(NeighborEnqueueError::Full)?;
        if pending
            .len()
            .checked_add(additional)
            .is_none_or(|total| total > config.max_queue_capacity)
        {
            return Err(NeighborEnqueueError::Full);
        }
        pending
            .try_reserve(additional)
            .map_err(|_| NeighborEnqueueError::Allocation)?;
        pending.extend(updates.iter().copied());
        Ok(())
    }

    pub fn front(&self) -> Option<&NeighborUpdate> {
        self.pending.front()
    }

    pub fn pop_front(&mut self) -> Option<NeighborUpdate> {
        self.pending.pop_front()
    }
}
