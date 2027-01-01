//! State shared by the tick owner; no second authority in features or SDK.

use std::collections::{BTreeMap, BTreeSet};

use arrow_game::change::CommitMint;
use arrow_game::item::InventoryError;
use arrow_game::types::{ConnGen, PlayerId};
use thiserror::Error;

use super::world::SpatialError;

pub use crate::state::world::SpatialChange;

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum StoreError {
    #[error("player is not admitted")]
    MissingPlayer,
    #[error("duplicate player identity or wire entity ID")]
    DuplicatePlayer,
    #[error("stale connection generation")]
    StaleConnection,
    #[error("missing or stale entity generation")]
    MissingEntity,
    #[error("invalid state input")]
    InvalidInput,
    #[error("state ID or generation exhausted")]
    Exhausted,
    #[error(transparent)]
    Inventory(#[from] InventoryError),
    #[error("spatial index rejected operation: {0:?}")]
    Spatial(SpatialError),
    #[error("operation belongs to a different state owner")]
    WrongOperation,
    #[error("invalid or stale mining session")]
    InvalidMiningState,
    #[error("inventory operation would discard an unhandled remainder")]
    InventoryRemainder,
    #[error("invalid persisted state record")]
    InvalidPersistRecord,
    #[error("startup restoration window is closed or incomplete")]
    RestoreClosed,
    #[error("saved player position is not the admitted indexed position")]
    RestorePoseMismatch,
    #[error("startup spatial restore rollback failed: {0:?}")]
    SpatialRollback(SpatialError),
    #[error("player action cannot change its own flight permission")]
    FlightPermission,
}

impl From<SpatialError> for StoreError {
    fn from(error: SpatialError) -> Self {
        Self::Spatial(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GameRuleValue {
    Bool(bool),
    Integer(i32),
}

pub struct SharedStore {
    rules: BTreeMap<String, GameRuleValue>,
    operators: BTreeSet<PlayerId>,
    scores: BTreeMap<String, BTreeMap<PlayerId, i32>>,
}

impl Default for SharedStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedStore {
    pub fn new() -> Self {
        Self {
            rules: BTreeMap::from([(
                "minecraft:block_drops".to_owned(),
                GameRuleValue::Bool(true),
            )]),
            operators: BTreeSet::new(),
            scores: BTreeMap::new(),
        }
    }

    /// Only startup configuration may establish initial operators and rules.
    /// Runtime mutations require the actual change executor's CommitMint.
    pub fn with_config(
        initial_rules: BTreeMap<String, GameRuleValue>,
        operators: impl IntoIterator<Item = PlayerId>,
    ) -> Self {
        let mut store = Self::new();
        store.rules.extend(initial_rules);
        store.operators.extend(operators);
        store
    }

    pub fn world_key(&self) -> &'static str {
        "minecraft:overworld"
    }

    pub fn is_operator(&self, id: PlayerId) -> bool {
        self.operators.contains(&id)
    }

    pub fn game_rule(&self, name: &str) -> Option<GameRuleValue> {
        self.rules.get(name).copied()
    }

    pub fn score(&self, objective: &str, player: PlayerId) -> Option<i32> {
        self.scores.get(objective)?.get(&player).copied()
    }

    /// Lifecycle-only grant after the connection owner has authorized the
    /// admitted identity and read its actual active generation.
    pub fn grant_operator_on_admission(
        &mut self,
        player: PlayerId,
        conn_gen: ConnGen,
        active_conn_gen: ConnGen,
    ) -> Result<(), StoreError> {
        if conn_gen != active_conn_gen {
            return Err(StoreError::StaleConnection);
        }
        self.operators.insert(player);
        Ok(())
    }

    /// Lifecycle-only removal for the active generation, including admission
    /// rollback. A stale disconnect must not clear a newer session's role.
    pub fn clear_operator_on_disconnect(
        &mut self,
        player: PlayerId,
        conn_gen: ConnGen,
        active_conn_gen: ConnGen,
    ) -> Result<(), StoreError> {
        if conn_gen != active_conn_gen {
            return Err(StoreError::StaleConnection);
        }
        self.operators.remove(&player);
        Ok(())
    }

    pub fn set_operator(&mut self, id: PlayerId, operator: bool, _mint: &CommitMint) -> bool {
        if operator {
            self.operators.insert(id)
        } else {
            self.operators.remove(&id)
        }
    }

    pub fn set_game_rule(
        &mut self,
        name: String,
        value: GameRuleValue,
        _mint: &CommitMint,
    ) -> bool {
        self.rules.insert(name, value) != Some(value)
    }

    pub fn set_score(
        &mut self,
        objective: String,
        player: PlayerId,
        value: i32,
        _mint: &CommitMint,
    ) -> bool {
        self.scores
            .entry(objective)
            .or_default()
            .insert(player, value)
            != Some(value)
    }
}
