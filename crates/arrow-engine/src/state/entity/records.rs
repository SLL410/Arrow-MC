//! Per-kind values owned by the single generational EntityStore.
use arrow_game::drops::DropEntitySnapshot;
use arrow_game::item::ItemStack;
use arrow_game::types::{EntityKey, EntityTypeId, PlayerId, Rotation, Vec3d};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::super::world::{SpatialEntry, SpatialId};

// Keep the existing durable drop format at its original persistence owner.
pub use crate::persist::{DropSaveRecord, PersistedDrop};

#[derive(Clone, Debug, PartialEq)]
pub struct DropEntityRecord {
    pub key: EntityKey,
    pub pos: Vec3d,
    pub velocity: Vec3d,
    /// Current motion collision result; the existing durable format has no ground flag.
    pub on_ground: bool,
    pub stack: ItemStack,
    pub age_ticks: i32,
    pub pickup_delay_ticks: u16,
    pub pickup_owner: Option<PlayerId>,
}

impl DropEntityRecord {
    pub fn snapshot(&self) -> Option<DropEntitySnapshot> {
        Some(DropEntitySnapshot {
            entity: self.key,
            stack: self.stack.clone(),
            position: self.pos,
            velocity: self.velocity,
            pickup_delay: self.pickup_delay_ticks,
            age: u16::try_from(self.age_ticks).ok()?,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LivingEntityRecord {
    pub key: EntityKey,
    pub entity_type: EntityTypeId,
    pub uuid: Uuid,
    pub pos: Vec3d,
    pub velocity: Vec3d,
    pub rot: Rotation,
    pub health: f32,
    pub max_health: f32,
    pub on_ground: bool,
    pub ai_cooldown_ticks: u16,
}

/// Per-entity durable representation. The persistence owner must validate
/// and restore this format before publishing a living record to the store.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LivingSaveRecord {
    pub key: EntityKey,
    pub entity_type: EntityTypeId,
    pub uuid: Uuid,
    pub pos: Vec3d,
    pub velocity: Vec3d,
    pub rot: Rotation,
    pub health: f32,
    pub max_health: f32,
    pub on_ground: bool,
    pub ai_cooldown_ticks: u16,
}

impl From<&LivingEntityRecord> for LivingSaveRecord {
    fn from(record: &LivingEntityRecord) -> Self {
        Self {
            key: record.key,
            entity_type: record.entity_type,
            uuid: record.uuid,
            pos: record.pos,
            velocity: record.velocity,
            rot: record.rot,
            health: record.health,
            max_health: record.max_health,
            on_ground: record.on_ground,
            ai_cooldown_ticks: record.ai_cooldown_ticks,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProjectileEntityRecord {
    pub key: EntityKey,
    pub entity_type: EntityTypeId,
    pub uuid: Uuid,
    pub pos: Vec3d,
    pub velocity: Vec3d,
    pub owner: Option<EntityKey>,
    pub in_ground: bool,
    pub age_ticks: u16,
}

/// The owner is the exact generational identity, not a live mutable reference.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectileSaveRecord {
    pub key: EntityKey,
    pub entity_type: EntityTypeId,
    pub uuid: Uuid,
    pub pos: Vec3d,
    pub velocity: Vec3d,
    pub owner: Option<EntityKey>,
    pub in_ground: bool,
    pub age_ticks: u16,
}

impl From<&ProjectileEntityRecord> for ProjectileSaveRecord {
    fn from(record: &ProjectileEntityRecord) -> Self {
        Self {
            key: record.key,
            entity_type: record.entity_type,
            uuid: record.uuid,
            pos: record.pos,
            velocity: record.velocity,
            owner: record.owner,
            in_ground: record.in_ground,
            age_ticks: record.age_ticks,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EntityRecord {
    ItemDrop(DropEntityRecord),
    Living(LivingEntityRecord),
    Projectile(ProjectileEntityRecord),
}

impl EntityRecord {
    pub fn key(&self) -> EntityKey {
        match self {
            Self::ItemDrop(v) => v.key,
            Self::Living(v) => v.key,
            Self::Projectile(v) => v.key,
        }
    }

    pub fn pos(&self) -> Vec3d {
        match self {
            Self::ItemDrop(v) => v.pos,
            Self::Living(v) => v.pos,
            Self::Projectile(v) => v.pos,
        }
    }

    pub fn as_drop(&self) -> Option<&DropEntityRecord> {
        if let Self::ItemDrop(record) = self {
            Some(record)
        } else {
            None
        }
    }

    pub fn as_living(&self) -> Option<&LivingEntityRecord> {
        if let Self::Living(record) = self {
            Some(record)
        } else {
            None
        }
    }

    pub fn as_projectile(&self) -> Option<&ProjectileEntityRecord> {
        if let Self::Projectile(record) = self {
            Some(record)
        } else {
            None
        }
    }

    pub(super) fn spatial_entry(&self) -> SpatialEntry {
        SpatialEntry {
            id: SpatialId::Entity(self.key()),
            position: self.pos(),
        }
    }
}
