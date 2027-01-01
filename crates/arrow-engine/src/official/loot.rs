//! Immutable official block loot table documents; no runtime file reads.
use super::{OfficialError, Registry, invalid, jar_reader::Jar, parse_json};
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) struct LootTables(BTreeMap<u32, Value>);

impl LootTables {
    pub(super) fn load(jar: &Jar<'_>, blocks: &Registry) -> Result<Self, OfficialError> {
        let mut tables = BTreeMap::new();
        let prefix = "data/minecraft/loot_table/blocks/";
        for path in jar.names() {
            let Some(name) = path
                .strip_prefix(prefix)
                .and_then(|path| path.strip_suffix(".json"))
            else {
                continue;
            };
            let value: Value = parse_json(path, &jar.read(path, 4 * 1024 * 1024)?)?;
            let object = value
                .as_object()
                .ok_or_else(|| invalid(format!("loot table is not an object: {path}")))?;
            if object.get("type").and_then(Value::as_str) != Some("minecraft:block")
                || object.get("pools").is_some_and(|pools| !pools.is_array())
            {
                return Err(invalid(format!("malformed block loot table: {path}")));
            }
            let block = blocks
                .id(name)
                .ok_or_else(|| invalid(format!("loot table for unknown block: {name}")))?;
            if tables.insert(block, value).is_some() {
                return Err(invalid(format!("duplicate block loot table: {name}")));
            }
        }
        if tables.is_empty() {
            return Err(invalid("missing official block loot tables"));
        }
        Ok(Self(tables))
    }

    pub(super) fn get(&self, block: u32) -> Option<&Value> {
        self.0.get(&block)
    }

    pub(super) fn len(&self) -> usize {
        self.0.len()
    }
}
