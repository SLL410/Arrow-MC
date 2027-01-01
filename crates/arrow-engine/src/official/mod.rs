//! OfficialData@v3: immutable, single-owner startup asset loader (R4/R5).
//!
//! Only this directory reads official data. The startup owner constructs one
//! value and lends pure read views to game rules. No runtime disk reads or
//! fallback registry IDs are performed.
mod block_entities;
mod blocks;
mod config;
mod furnace;
mod items;
mod jar_reader;
mod loader;
mod loot;
mod tags;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use block_entities::BlockEntities;
use blocks::{Blocks, Transforms};
use config::ConfigData;
use items::Items;
use loot::LootTables;
use tags::{BlockTags, ItemTags};

pub use blocks::BlockTransform;
pub use furnace::{OfficialCookingFuel, OfficialSmeltingRecipe};

use self::loader::{
    PACKETS_SHA, PacketReport, Registry, RegistryReport, SERVER_SHA, invalid, parse_json,
    read_file, validate_hash, with_namespace,
};

#[derive(Debug, thiserror::Error)]
pub enum OfficialError {
    #[error("official asset {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid official assets: {0}")]
    Invalid(String),
}

/// Name resolution at a string boundary preserves the exact unrecognized input.
/// Only a successfully resolved integer ID should enter game rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameResolution<T> {
    Known(T),
    Unknown(String),
}

/// Immutable official game data owned by startup/engine; no interior mutability.
pub struct OfficialData {
    blocks: Blocks,
    blocks_report_sha256: [u8; 32],
    items: Items,
    furnace: furnace::FurnaceData,
    effects: Registry,
    entities: Registry,
    block_entities: BlockEntities,
    tags: BlockTags,
    item_tags: ItemTags,
    configuration: ConfigData,
    loot: LootTables,
    packets: PacketReport,
    transforms: Transforms,
    overworld_sea_level: i32,
}
