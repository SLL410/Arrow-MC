//! Single-owner generational slots and transaction-local staging.
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Unbounded};

use crate::persist::PERSIST_SCHEMA_VERSION;
use arrow_game::change::CommitMint;
use arrow_game::item::ItemStack;
use arrow_game::types::{
    EntityGen, EntityId, EntityKey, EntityTypeId, PlayerId, Rotation, SaveGen, Vec3d,
};
use uuid::Uuid;

use super::super::shared::{SpatialChange, StoreError};
use super::super::world::{SpatialCellGrid, SpatialEntry};
use super::records::{
    DropEntityRecord, DropSaveRecord, EntityRecord, LivingEntityRecord, ProjectileEntityRecord,
};

fn valid_age(age: i32) -> bool {
    age == -32768 || (0..=6000).contains(&age)
}

fn valid_delay(delay: u16) -> bool {
    delay <= 32767
}

struct EntitySlot {
    generation: EntityGen,
    record: Option<EntityRecord>,
}

// The MC 26.3 entity wire field is a signed VarInt; never mint an ID that
// cannot be sent. Player and fresh world-entity allocation share this one stream.
const WIRE_END_EXCLUSIVE: u64 = i32::MAX as u64 + 1;

pub struct EntityStore {
    slots: BTreeMap<EntityId, EntitySlot>,
    free: BTreeSet<EntityId>,
    live_ids: BTreeSet<EntityId>,
    // Derived index of IDs only, preserving the drop-only hot path and counts.
    drop_ids: BTreeSet<EntityId>,
    next_id: EntityId,
    startup_restore_open: bool,
    spawned_entities_total: u64,
}

impl EntityStore {
    /// Seed the shared fresh wire-ID allocator. Player admissions and new
    /// world entities draw from the same monotonic stream; only retired world slots reuse IDs.
    pub fn new(first_id: EntityId) -> Self {
        Self {
            slots: BTreeMap::new(),
            free: BTreeSet::new(),
            live_ids: BTreeSet::new(),
            drop_ids: BTreeSet::new(),
            next_id: first_id,
            startup_restore_open: true,
            spawned_entities_total: 0,
        }
    }

    /// Fresh wire ID for player lifecycle. Calling this consumes the ID even
    /// if admission subsequently fails; it can never collide with a later world entity.
    pub fn alloc_entity_id(&mut self) -> Result<EntityId, StoreError> {
        let id = self.next_id;
        if id.0 == 0 || id.0 >= WIRE_END_EXCLUSIVE || self.slots.contains_key(&id) {
            return Err(StoreError::Exhausted);
        }
        self.next_id = EntityId(id.0.checked_add(1).ok_or(StoreError::Exhausted)?);
        self.startup_restore_open = false;
        Ok(id)
    }

    /// Legacy ownerless startup restore. Affinity and infinite age must use
    /// the explicit owner-aware path rather than silently losing either field.
    pub fn restore_drops_from_record(
        &mut self,
        record: &DropSaveRecord,
    ) -> Result<PreparedDropRestore<'_>, StoreError> {
        if record
            .drops
            .iter()
            .any(|drop| drop.pickup_owner.is_some() || drop.infinite_age)
        {
            return Err(StoreError::InvalidPersistRecord);
        }
        self.restore_drops_from_record_with_owner_ids(record, &BTreeMap::new())
    }

    /// Prepare the complete persisted drop set before player admissions or any
    /// allocator use. The lifecycle owner has reserved stable logical player
    /// IDs for persisted owner UUIDs. No live owner or index changes until install.
    pub fn restore_drops_from_record_with_owner_ids(
        &mut self,
        record: &DropSaveRecord,
        owner_ids: &BTreeMap<Uuid, PlayerId>,
    ) -> Result<PreparedDropRestore<'_>, StoreError> {
        if !self.startup_restore_open
            || !self.slots.is_empty()
            || !self.live_ids.is_empty()
            || !self.free.is_empty()
            || !self.drop_ids.is_empty()
        {
            return Err(StoreError::RestoreClosed);
        }
        if record.schema_version != PERSIST_SCHEMA_VERSION
            || self.next_id.0 == 0
            || self.next_id.0 > WIRE_END_EXCLUSIVE
        {
            return Err(StoreError::InvalidPersistRecord);
        }
        if record.save_gen.0 == u64::MAX {
            return Err(StoreError::Exhausted);
        }
        let mut slots = BTreeMap::new();
        let mut live_ids = BTreeSet::new();
        let mut next_id = self.next_id;
        for drop in &record.drops {
            let key = drop.entity;
            let age_ticks = if drop.infinite_age {
                if drop.age_ticks != 0 {
                    return Err(StoreError::InvalidPersistRecord);
                }
                -32768
            } else {
                if drop.age_ticks > 6000 {
                    return Err(StoreError::InvalidPersistRecord);
                }
                i32::try_from(drop.age_ticks).map_err(|_| StoreError::InvalidPersistRecord)?
            };
            let pickup_owner = match drop.pickup_owner {
                Some(uuid) => Some(
                    *owner_ids
                        .get(&uuid)
                        .ok_or(StoreError::InvalidPersistRecord)?,
                ),
                None => None,
            };
            let pickup_delay_ticks = u16::try_from(drop.pickup_delay_ticks)
                .map_err(|_| StoreError::InvalidPersistRecord)?;
            if key.id.0 == 0
                || key.id.0 >= WIRE_END_EXCLUSIVE
                || !drop.pos.is_finite()
                || !drop.velocity.is_finite()
                || drop.item.count == 0
                || !valid_delay(pickup_delay_ticks)
                || !live_ids.insert(key.id)
            {
                return Err(StoreError::InvalidPersistRecord);
            }
            next_id = next_id.max(EntityId(
                key.id.0.checked_add(1).ok_or(StoreError::Exhausted)?,
            ));
            slots.insert(
                key.id,
                EntitySlot {
                    generation: key.r#gen,
                    record: Some(EntityRecord::ItemDrop(DropEntityRecord {
                        key,
                        pos: drop.pos,
                        velocity: drop.velocity,
                        on_ground: false,
                        stack: drop.item.clone(),
                        age_ticks,
                        pickup_delay_ticks,
                        pickup_owner,
                    })),
                },
            );
        }
        Ok(PreparedDropRestore {
            owner: self,
            slots,
            live_ids,
            next_id,
            save_gen: record.save_gen,
        })
    }

    pub fn get_record(&self, key: EntityKey) -> Option<&EntityRecord> {
        let slot = self.slots.get(&key.id)?;
        if slot.generation != key.r#gen {
            return None;
        }
        slot.record.as_ref()
    }

    pub fn get(&self, key: EntityKey) -> Option<&DropEntityRecord> {
        self.get_record(key)?.as_drop()
    }
    /// Identity liveness (not living-kind health), checked against generation.
    pub fn is_alive(&self, key: EntityKey) -> bool {
        self.get_record(key).is_some()
    }

    fn indexed_record(&self, id: &EntityId) -> &EntityRecord {
        self.slots
            .get(id)
            .and_then(|slot| slot.record.as_ref())
            .expect("live index points to its owner")
    }

    pub fn records_iter(&self) -> impl Iterator<Item = &EntityRecord> {
        self.live_ids.iter().map(move |id| self.indexed_record(id))
    }
    pub fn record_count(&self) -> usize {
        self.live_ids.len()
    }
    /// Gross committed new live entity generations, not net population,
    /// allocator reservations, startup restores or player admissions.
    /// u64::MAX is an exhausted measurement, not a valid later delta.
    pub fn spawned_entities_total(&self) -> u64 {
        self.spawned_entities_total
    }

    /// Legacy drop projection; never serialize or process another kind as a drop.
    pub fn iter(&self) -> impl Iterator<Item = &DropEntityRecord> {
        self.drop_ids
            .iter()
            .filter_map(move |id| self.indexed_record(id).as_drop())
    }
    pub fn len(&self) -> usize {
        self.drop_ids.len()
    }
    pub fn is_empty(&self) -> bool {
        self.drop_ids.is_empty()
    }

    /// Validate the actual allocator's reusable generations plus fresh wire
    /// range before reservation. No assumed or fabricated capacity.
    pub fn can_reserve_drops(&self, count: usize) -> Result<(), StoreError> {
        let fresh = u64::try_from(count.saturating_sub(self.free.len()))
            .map_err(|_| StoreError::Exhausted)?;
        if fresh == 0 {
            return Ok(());
        }
        if self.next_id.0 == 0
            || self
                .next_id
                .0
                .checked_add(fresh)
                .is_none_or(|end| end > WIRE_END_EXCLUSIVE)
        {
            return Err(StoreError::Exhausted);
        }
        Ok(())
    }

    pub fn stage(&mut self) -> EntityStage<'_> {
        let next_id = self.next_id;
        let live = self.live_ids.len();
        EntityStage {
            owner: self,
            edits: BTreeMap::new(),
            last_reused: None,
            next_id,
            live,
        }
    }
}

/// Move-only startup candidate. Actual world index installation precedes
/// owner publication; a failed or dropped candidate changes no live records.
pub struct PreparedDropRestore<'a> {
    owner: &'a mut EntityStore,
    slots: BTreeMap<EntityId, EntitySlot>,
    live_ids: BTreeSet<EntityId>,
    next_id: EntityId,
    save_gen: SaveGen,
}

impl PreparedDropRestore<'_> {
    /// Actual persisted generation seed for the world persistence owner.
    pub fn save_gen(&self) -> SaveGen {
        self.save_gen
    }

    pub fn install(self, spatial: &mut SpatialCellGrid) -> Result<(), StoreError> {
        let drop_ids = self.live_ids.clone();
        let mut inserted: Vec<SpatialEntry> = Vec::with_capacity(self.live_ids.len());
        for slot in self.slots.values() {
            let entry = slot
                .record
                .as_ref()
                .expect("prepared live drop")
                .spatial_entry();
            if let Err(error) = spatial.insert(entry) {
                let mut rollback_error = None;
                for entry in inserted.into_iter().rev() {
                    if let Err(failure) = spatial.remove(entry)
                        && rollback_error.is_none()
                    {
                        rollback_error = Some(failure);
                    }
                }
                return Err(
                    rollback_error.map_or(StoreError::Spatial(error), StoreError::SpatialRollback)
                );
            }
            inserted.push(entry);
        }
        self.owner.slots = self.slots;
        self.owner.drop_ids = drop_ids;
        self.owner.live_ids = self.live_ids;
        self.owner.next_id = self.next_id;
        self.owner.startup_restore_open = false;
        Ok(())
    }
}

pub struct EntityStage<'a> {
    owner: &'a mut EntityStore,
    edits: BTreeMap<EntityId, EntitySlot>,
    last_reused: Option<EntityId>,
    next_id: EntityId,
    live: usize,
}

impl EntityStage<'_> {
    fn slot(&self, id: EntityId) -> Option<&EntitySlot> {
        self.edits.get(&id).or_else(|| self.owner.slots.get(&id))
    }

    pub fn get_record(&self, key: EntityKey) -> Option<&EntityRecord> {
        let slot = self.slot(key.id)?;
        if slot.generation != key.r#gen {
            return None;
        }
        slot.record.as_ref()
    }
    pub fn get(&self, key: EntityKey) -> Option<&DropEntityRecord> {
        self.get_record(key)?.as_drop()
    }
    pub fn record_count(&self) -> usize {
        self.live
    }

    /// Preview the staged owner in ID order. Existing IDs (including reuse)
    /// precede the monotonic fresh IDs; retired slots contribute no values.
    pub fn records_iter(&self) -> impl Iterator<Item = &EntityRecord> {
        self.owner
            .slots
            .keys()
            .filter_map(move |id| self.slot(*id)?.record.as_ref())
            .chain(
                self.edits
                    .iter()
                    .filter(move |(id, _)| !self.owner.slots.contains_key(*id))
                    .filter_map(|(_, slot)| slot.record.as_ref()),
            )
    }

    pub fn spawn_drop(
        &mut self,
        pos: Vec3d,
        velocity: Vec3d,
        stack: ItemStack,
        pickup_delay_ticks: u16,
        pickup_owner: Option<PlayerId>,
    ) -> Result<EntityKey, StoreError> {
        if !pos.is_finite()
            || !velocity.is_finite()
            || stack.count == 0
            || !valid_delay(pickup_delay_ticks)
        {
            return Err(StoreError::InvalidInput);
        }
        self.spawn_record(|key| {
            EntityRecord::ItemDrop(DropEntityRecord {
                key,
                pos,
                velocity,
                on_ground: false,
                stack,
                age_ticks: 0,
                pickup_delay_ticks,
                pickup_owner,
            })
        })
    }

    pub fn spawn_living(
        &mut self,
        entity_type: EntityTypeId,
        uuid: Uuid,
        pos: Vec3d,
        rot: Rotation,
        max_health: f32,
    ) -> Result<EntityKey, StoreError> {
        if !pos.is_finite()
            || !rot.yaw.is_finite()
            || !rot.pitch.is_finite()
            || !max_health.is_finite()
            || max_health <= 0.0
        {
            return Err(StoreError::InvalidInput);
        }
        self.spawn_record(|key| {
            EntityRecord::Living(LivingEntityRecord {
                key,
                entity_type,
                uuid,
                pos,
                velocity: Vec3d::new(0.0, 0.0, 0.0),
                rot,
                health: max_health,
                max_health,
                on_ground: false,
                ai_cooldown_ticks: 0,
            })
        })
    }

    pub fn spawn_projectile(
        &mut self,
        entity_type: EntityTypeId,
        uuid: Uuid,
        pos: Vec3d,
        velocity: Vec3d,
        owner: Option<EntityKey>,
    ) -> Result<EntityKey, StoreError> {
        if !pos.is_finite() || !velocity.is_finite() {
            return Err(StoreError::InvalidInput);
        }
        self.spawn_record(|key| {
            EntityRecord::Projectile(ProjectileEntityRecord {
                key,
                entity_type,
                uuid,
                pos,
                velocity,
                owner,
                in_ground: false,
                age_ticks: 0,
            })
        })
    }

    fn spawn_record(
        &mut self,
        make: impl FnOnce(EntityKey) -> EntityRecord,
    ) -> Result<EntityKey, StoreError> {
        let live = self.live.checked_add(1).ok_or(StoreError::Exhausted)?;
        let available = match self.last_reused {
            Some(last) => self.owner.free.range((Excluded(last), Unbounded)).next(),
            None => self.owner.free.first(),
        }
        .copied();
        let (key, reuse) = if let Some(id) = available {
            let slot = self.slot(id).ok_or(StoreError::MissingEntity)?;
            if slot.record.is_some() {
                return Err(StoreError::InvalidInput);
            }
            (
                EntityKey {
                    id,
                    r#gen: slot.generation,
                },
                true,
            )
        } else {
            let id = self.next_id;
            if id.0 == 0 || id.0 >= WIRE_END_EXCLUSIVE {
                return Err(StoreError::Exhausted);
            }
            if self.slot(id).is_some() {
                return Err(StoreError::InvalidInput);
            }
            let next = id.0.checked_add(1).ok_or(StoreError::Exhausted)?;
            self.next_id = EntityId(next);
            (
                EntityKey {
                    id,
                    r#gen: EntityGen(0),
                },
                false,
            )
        };
        if reuse {
            self.last_reused = Some(key.id);
        }
        self.live = live;
        self.edits.insert(
            key.id,
            EntitySlot {
                generation: key.r#gen,
                record: Some(make(key)),
            },
        );
        Ok(key)
    }

    pub fn set_drop_stack(
        &mut self,
        key: EntityKey,
        stack: ItemStack,
        pickup_delay_ticks: Option<u16>,
        age_ticks: Option<i32>,
    ) -> Result<bool, StoreError> {
        let previous = match self.get_record(key) {
            Some(EntityRecord::ItemDrop(record)) => Some(record),
            Some(_) => return Err(StoreError::MissingEntity),
            None => None,
        };
        // Preserve the legacy invalid-count/missing-key precedence, while
        // R425 requires a live non-drop key to be rejected as MissingEntity.
        if stack.count == 0 {
            return Err(StoreError::InvalidInput);
        }
        let previous = previous.ok_or(StoreError::MissingEntity)?;
        let delay = pickup_delay_ticks.unwrap_or(previous.pickup_delay_ticks);
        let age = age_ticks.unwrap_or(previous.age_ticks);
        if !valid_age(age) || !valid_delay(delay) {
            return Err(StoreError::InvalidInput);
        }
        if previous.stack == stack
            && previous.age_ticks == age
            && previous.pickup_delay_ticks == delay
        {
            return Ok(false);
        }
        let mut record = previous.clone();
        record.stack = stack;
        record.pickup_delay_ticks = delay;
        record.age_ticks = age;
        self.edits.insert(
            key.id,
            EntitySlot {
                generation: key.r#gen,
                record: Some(EntityRecord::ItemDrop(record)),
            },
        );
        Ok(true)
    }

    /// Set the actual generational drop's candidate motion. The existing
    /// spatial prepare/commit moves its index only with the sealed owner.
    pub fn set_drop_motion(
        &mut self,
        key: EntityKey,
        pos: Vec3d,
        velocity: Vec3d,
        on_ground: bool,
    ) -> Result<bool, StoreError> {
        let previous = self.get(key).ok_or(StoreError::MissingEntity)?;
        if !pos.is_finite() || !velocity.is_finite() {
            return Err(StoreError::InvalidInput);
        }
        if previous.pos == pos && previous.velocity == velocity && previous.on_ground == on_ground {
            return Ok(false);
        }
        let record = DropEntityRecord {
            pos,
            velocity,
            on_ground,
            ..previous.clone()
        };
        self.edits.insert(
            key.id,
            EntitySlot {
                generation: key.r#gen,
                record: Some(EntityRecord::ItemDrop(record)),
            },
        );
        Ok(true)
    }

    /// Apply a planned tick's timer evolution without pretending that the
    /// infinite sentinels are ordinary ages or delays.
    pub fn tick_drop_timers(
        &mut self,
        key: EntityKey,
        age_ticks: i32,
        pickup_delay_ticks: u16,
    ) -> Result<bool, StoreError> {
        let previous = self.get(key).ok_or(StoreError::MissingEntity)?;
        if !valid_age(age_ticks)
            || !valid_delay(pickup_delay_ticks)
            || (previous.age_ticks == -32768 && age_ticks != -32768)
            || (previous.age_ticks != -32768
                && (age_ticks == -32768 || age_ticks < previous.age_ticks))
            || (previous.pickup_delay_ticks == 32767 && pickup_delay_ticks != 32767)
            || (previous.pickup_delay_ticks != 32767
                && pickup_delay_ticks > previous.pickup_delay_ticks)
        {
            return Err(StoreError::InvalidInput);
        }
        if previous.age_ticks == age_ticks && previous.pickup_delay_ticks == pickup_delay_ticks {
            return Ok(false);
        }
        let mut record = previous.clone();
        record.age_ticks = age_ticks;
        record.pickup_delay_ticks = pickup_delay_ticks;
        self.edits.insert(
            key.id,
            EntitySlot {
                generation: key.r#gen,
                record: Some(EntityRecord::ItemDrop(record)),
            },
        );
        Ok(true)
    }

    pub fn set_living_pose_and_health(
        &mut self,
        key: EntityKey,
        pos: Vec3d,
        velocity: Vec3d,
        rot: Rotation,
        health: f32,
        on_ground: bool,
    ) -> Result<bool, StoreError> {
        let previous = self
            .get_record(key)
            .ok_or(StoreError::MissingEntity)?
            .as_living()
            .ok_or(StoreError::WrongOperation)?;
        if !pos.is_finite()
            || !velocity.is_finite()
            || !rot.yaw.is_finite()
            || !rot.pitch.is_finite()
            || !health.is_finite()
            || health < 0.0
            || health > previous.max_health
        {
            return Err(StoreError::InvalidInput);
        }
        let record = LivingEntityRecord {
            pos,
            velocity,
            rot,
            health,
            on_ground,
            ..previous.clone()
        };
        if &record == previous {
            return Ok(false);
        }
        self.edits.insert(
            key.id,
            EntitySlot {
                generation: key.r#gen,
                record: Some(EntityRecord::Living(record)),
            },
        );
        Ok(true)
    }

    pub fn set_projectile_motion(
        &mut self,
        key: EntityKey,
        pos: Vec3d,
        velocity: Vec3d,
        in_ground: bool,
        age_ticks: u16,
    ) -> Result<bool, StoreError> {
        let previous = self
            .get_record(key)
            .ok_or(StoreError::MissingEntity)?
            .as_projectile()
            .ok_or(StoreError::WrongOperation)?;
        if !pos.is_finite() || !velocity.is_finite() {
            return Err(StoreError::InvalidInput);
        }
        let record = ProjectileEntityRecord {
            pos,
            velocity,
            in_ground,
            age_ticks,
            ..previous.clone()
        };
        if &record == previous {
            return Ok(false);
        }
        self.edits.insert(
            key.id,
            EntitySlot {
                generation: key.r#gen,
                record: Some(EntityRecord::Projectile(record)),
            },
        );
        Ok(true)
    }

    pub fn despawn(&mut self, key: EntityKey) -> Result<DropEntityRecord, StoreError> {
        let record = self.get(key).ok_or(StoreError::MissingEntity)?.clone();
        self.retire(key)?;
        Ok(record)
    }

    pub fn despawn_record(&mut self, key: EntityKey) -> Result<EntityRecord, StoreError> {
        let record = self
            .get_record(key)
            .ok_or(StoreError::MissingEntity)?
            .clone();
        self.retire(key)?;
        Ok(record)
    }

    fn retire(&mut self, key: EntityKey) -> Result<(), StoreError> {
        // At the generation ceiling retire the ID permanently rather than
        // leaving an immortal entity or ever making an old key live again.
        let next_gen = key.r#gen.0.saturating_add(1);
        let live = self.live.checked_sub(1).ok_or(StoreError::InvalidInput)?;
        self.edits.insert(
            key.id,
            EntitySlot {
                generation: EntityGen(next_gen),
                record: None,
            },
        );
        self.live = live;
        Ok(())
    }

    pub fn has_changes(&self) -> bool {
        self.next_id != self.owner.next_id
            || self.edits.iter().any(|(id, candidate)| {
                self.owner.slots.get(id).is_none_or(|before| {
                    before.generation != candidate.generation || before.record != candidate.record
                })
            })
    }

    pub fn spatial_changes(&self) -> Vec<SpatialChange> {
        let mut changes = Vec::new();
        for (id, edit) in &self.edits {
            let before = self
                .owner
                .slots
                .get(id)
                .and_then(|slot| slot.record.as_ref());
            match (before, edit.record.as_ref()) {
                (None, Some(after)) => changes.push(SpatialChange::Insert(after.spatial_entry())),
                (Some(before), None) => changes.push(SpatialChange::Remove(before.spatial_entry())),
                (Some(before), Some(after)) if before.key() != after.key() => {
                    changes.push(SpatialChange::Remove(before.spatial_entry()));
                    changes.push(SpatialChange::Insert(after.spatial_entry()));
                }
                (Some(before), Some(after)) if before.pos() != after.pos() => {
                    changes.push(SpatialChange::Relocate {
                        from: before.spatial_entry(),
                        to: after.pos(),
                    });
                }
                (None, None) | (Some(_), Some(_)) => {}
            }
        }
        changes
    }

    /// Commit touched slots only, after the caller prevalidates the single
    /// world spatial index and every other owner stage. No stale borrow can
    /// interleave while this stage holds the unique owner borrow.
    pub fn commit(self, _mint: &CommitMint) {
        let mut spawned = 0u64;
        for (id, slot) in self.edits {
            let installed_key = slot.record.as_ref().map(EntityRecord::key);
            if slot
                .record
                .as_ref()
                .is_some_and(|record| record.as_drop().is_some())
            {
                self.owner.drop_ids.insert(id);
            } else {
                self.owner.drop_ids.remove(&id);
            }
            if slot.record.is_some() {
                self.owner.free.remove(&id);
                self.owner.live_ids.insert(id);
            } else {
                if slot.generation.0 == u32::MAX {
                    self.owner.free.remove(&id);
                } else {
                    self.owner.free.insert(id);
                }
                self.owner.live_ids.remove(&id);
            }
            let previous = self.owner.slots.insert(id, slot);
            if let Some(key) = installed_key
                && previous
                    .as_ref()
                    .and_then(|slot| slot.record.as_ref())
                    .is_none_or(|record| record.key() != key)
            {
                spawned += 1;
            }
        }
        self.owner.next_id = self.next_id;
        self.owner.startup_restore_open = false;
        debug_assert_eq!(self.owner.live_ids.len(), self.live);
        // Publish the count only after the sealed install finishes. Staged
        // rollback and an interrupted/uncertain partial install do not count.
        let total = self.owner.spawned_entities_total.saturating_add(spawned);
        if total == u64::MAX && spawned != 0 {
            tracing::error!("committed spawned entity telemetry exhausted");
        }
        self.owner.spawned_entities_total = total;
    }
}
