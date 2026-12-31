//! Versioned snapshots at the persistence boundary. No live game-state owner.

use std::collections::{BTreeMap, BTreeSet};

use arrow_game::{
    item::ItemStack,
    types::{
        BlockStateId, ChunkPos, EntityKey, GameMode, LocalPos, MobEffectId, Rotation, SaveGen,
        Vec3d,
    },
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::worker::PersistError;

/// Version of the storage schema, independent of the snapshot generation.
pub const PERSIST_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WorldStorageKey(String);

impl WorldStorageKey {
    /// Stable instance/dimension storage key, not a filesystem path.
    pub fn new(name: impl Into<String>) -> Result<Self, PersistError> {
        let name = name.into();
        if name.is_empty() || name.len() > 100 {
            return Err(PersistError::InvalidRecord(
                "world storage key must be 1..=100 UTF-8 bytes".into(),
            ));
        }
        Ok(Self(name))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(super) fn directory_name(&self) -> String {
        hex::encode(self.0.as_bytes())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedEffect {
    pub effect: MobEffectId,
    pub amplifier: u8,
    pub remaining_ticks: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlayerSaveRecord {
    pub schema_version: u32,
    pub uuid: Uuid,
    pub save_gen: SaveGen,
    pub pos: Vec3d,
    pub rot: Rotation,
    pub gamemode: GameMode,
    pub allow_flight: bool,
    pub flying: bool,
    pub held_slot: u8,
    pub slots: BTreeMap<u8, ItemStack>,
    pub effects: Vec<SavedEffect>,
}

impl PlayerSaveRecord {
    pub(super) fn validate(&self) -> Result<(), PersistError> {
        validate_version(self.schema_version)?;
        if !self.pos.is_finite() || !self.rot.yaw.is_finite() || !self.rot.pitch.is_finite() {
            return Err(invalid("non-finite player position or rotation"));
        }
        if self.held_slot >= 9
            || self.slots.iter().any(|(&slot, item)| slot >= 41 || item.count == 0)
        {
            return Err(invalid("invalid held slot or inventory snapshot"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChunkDeltaRecord {
    pub schema_version: u32,
    pub chunk: ChunkPos,
    pub save_gen: SaveGen,
    // JSON object keys cannot encode LocalPos structs. Ordered entry pairs are
    // lossless, and unlike a normal map deserializer reject duplicate positions.
    #[serde(with = "block_entries")]
    pub blocks: BTreeMap<LocalPos, BlockStateId>,
}

impl ChunkDeltaRecord {
    pub(super) fn validate(&self) -> Result<(), PersistError> {
        validate_version(self.schema_version)?;
        if self.blocks.keys().any(|pos| pos.x >= 16 || pos.z >= 16) {
            return Err(invalid("out-of-chunk block position"));
        }
        Ok(())
    }
}

/// Physical state for restoring a ground-item entity, including its generation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PersistedDrop {
    pub entity: EntityKey,
    pub pos: Vec3d,
    pub velocity: Vec3d,
    pub item: ItemStack,
    // Finite age is 0..=6000; infinite age has exactly one persisted
    // representation (infinite_age=true, age_ticks=0).
    pub age_ticks: u32,
    pub pickup_delay_ticks: u32,
    #[serde(default)]
    pub pickup_owner: Option<Uuid>,
    #[serde(default)]
    pub infinite_age: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DropSaveRecord {
    pub schema_version: u32,
    pub save_gen: SaveGen,
    pub drops: Vec<PersistedDrop>,
}

impl DropSaveRecord {
    pub(super) fn validate(&self) -> Result<(), PersistError> {
        validate_version(self.schema_version)?;
        let mut ids = BTreeSet::new();
        for drop in &self.drops {
            if !drop.pos.is_finite() || !drop.velocity.is_finite()
                || drop.item.count == 0 || drop.pickup_delay_ticks > 32767
            {
                return Err(invalid("invalid ground-item snapshot"));
            }
            if (drop.infinite_age && drop.age_ticks != 0)
                || (!drop.infinite_age && drop.age_ticks > 6000)
            {
                return Err(invalid("invalid ground-item age"));
            }
            // Two generations of the same live entity ID cannot coexist.
            if !ids.insert(drop.entity.id) {
                return Err(invalid("duplicate ground-item entity ID"));
            }
        }
        Ok(())
    }
}

/// A world save snapshot. Chunk and ground-item writes have separate keys and
/// generations; atomicity spanning them belongs to the future WAL, not this file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum WorldDeltaRecord {
    Chunk(ChunkDeltaRecord),
    Drops(DropSaveRecord),
}

fn validate_version(version: u32) -> Result<(), PersistError> {
    if version != PERSIST_SCHEMA_VERSION {
        return Err(PersistError::UnsupportedSchema(version));
    }
    Ok(())
}

fn invalid(reason: &str) -> PersistError {
    PersistError::InvalidRecord(reason.to_owned())
}

mod block_entries {
    use super::*;
    use serde::{Deserializer, Serializer, de};

    pub fn serialize<S>(
        blocks: &BTreeMap<LocalPos, BlockStateId>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_seq(blocks)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<BTreeMap<LocalPos, BlockStateId>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let entries = Vec::<(LocalPos, BlockStateId)>::deserialize(deserializer)?;
        let mut blocks = BTreeMap::new();
        for (pos, state) in entries {
            if blocks.insert(pos, state).is_some() {
                return Err(de::Error::custom("duplicate block position in snapshot"));
            }
        }
        Ok(blocks)
    }
}
