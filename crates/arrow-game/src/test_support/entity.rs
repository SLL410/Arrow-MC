//! Owned drop records with generational key checks and deterministic allocation.

use std::collections::BTreeMap;

use crate::item::ItemStack;
use crate::types::{EntityGen, EntityId, EntityKey, PlayerId, Vec3d};

#[derive(Clone, Debug, PartialEq)]
pub struct MemoryDrop {
    pub entity: EntityKey,
    pub item: ItemStack,
    pub position: Vec3d,
    pub velocity: Vec3d,
    pub pickup_delay_ticks: u32,
    pub age_ticks: i32,
    pub pickup_owner: Option<PlayerId>,
}

#[derive(Default)]
pub struct MemoryEntityStore {
    drops: BTreeMap<EntityId, MemoryDrop>,
    retired: BTreeMap<EntityId, EntityGen>,
    next_id: u64,
}

impl MemoryEntityStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Explicit setup for a test scenario. Duplicate live IDs and stale
    /// generations are rejected, even if the test inserts entities out of order.
    pub fn insert_drop(&mut self, drop: MemoryDrop) -> bool {
        let id = drop.entity.id;
        if drop.item.count == 0
            || !drop.position.is_finite()
            || !drop.velocity.is_finite()
            || (drop.age_ticks != -32768 && !(0..=6000).contains(&drop.age_ticks))
            || drop.pickup_delay_ticks > 32767
            || self.drops.contains_key(&id)
            || self
                .retired
                .get(&id)
                .is_some_and(|old| drop.entity.r#gen <= *old)
        {
            return false;
        }
        let Some(after) = id.0.checked_add(1) else {
            return false;
        };
        self.next_id = self.next_id.max(after);
        self.retired.remove(&id);
        self.drops.insert(id, drop);
        true
    }

    pub fn drop(&self, key: EntityKey) -> Option<&MemoryDrop> {
        self.drops.get(&key.id).filter(|drop| drop.entity == key)
    }

    pub fn drops(&self) -> impl Iterator<Item = &MemoryDrop> {
        self.drops.values()
    }

    pub(super) fn live_count(&self) -> usize {
        self.drops.len()
    }

    pub(super) fn next_id(&self) -> u64 {
        self.next_id
    }

    pub(super) fn live_drop(&self, id: EntityId) -> Option<&MemoryDrop> {
        self.drops.get(&id)
    }

    /// Publish only individually staged, validated writes. No other entity
    /// is visited. The runner is the sole caller after its atomic preflight.
    pub(super) fn commit_updates(
        &mut self,
        updates: BTreeMap<EntityId, Option<MemoryDrop>>,
        next_id: u64,
    ) {
        for (id, update) in updates {
            match update {
                Some(drop) => {
                    self.retired.remove(&id);
                    self.drops.insert(id, drop);
                }
                None => {
                    if let Some(old) = self.drops.remove(&id) {
                        self.retired.insert(id, old.entity.r#gen);
                    }
                }
            }
        }
        self.next_id = next_id;
    }
}
