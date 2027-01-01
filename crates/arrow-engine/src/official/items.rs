//! Official item defaults and mining components (generated item component reports).
use super::tags::BlockTags;
use super::{OfficialError, Registry, invalid, parse_json, read_file};
use arrow_game::types::{ItemId, ToolKind};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

const ITEM_COMPONENTS_SHA: &str =
    "ed23968436e99a7b08e9f5b88950cf77c9bf4cf699508796b6644941b553210d";

#[derive(serde::Deserialize)]
struct RawItem {
    components: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Material {
    Wood,
    Stone,
    Copper,
    Iron,
    Diamond,
    Netherite,
    Gold,
}

impl Material {
    fn from_official_name(name: &str) -> Result<Self, OfficialError> {
        match name {
            "wooden" => Ok(Self::Wood),
            "stone" => Ok(Self::Stone),
            "copper" => Ok(Self::Copper),
            "iron" => Ok(Self::Iron),
            "diamond" => Ok(Self::Diamond),
            "netherite" => Ok(Self::Netherite),
            "golden" => Ok(Self::Gold),
            _ => Err(invalid(format!("unknown official tool material: {name}"))),
        }
    }
}

#[derive(Debug)]
pub(super) struct ToolProfile {
    pub(super) kind: ToolKind,
    pub(super) material: Option<Material>,
    pub(super) nominal_speed: f32,
    default_speed: f32,
    rules: Vec<ToolRule>,
}

#[derive(Debug)]
struct ToolRule {
    blocks: BTreeSet<u32>,
    speed: Option<f32>,
    correct_for_drops: Option<bool>,
}

#[derive(Debug, serde::Deserialize)]
struct RawRule {
    blocks: BlockSelector,
    speed: Option<f32>,
    correct_for_drops: Option<bool>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(untagged)]
enum BlockSelector {
    One(String),
    Many(Vec<String>),
}

impl BlockSelector {
    fn compile(&self, blocks: &Registry, tags: &BlockTags) -> Result<BTreeSet<u32>, OfficialError> {
        let mut ids = BTreeSet::new();
        let mut add = |name: &str| -> Result<(), OfficialError> {
            if name.starts_with('#') {
                let members = tags
                    .members(name)
                    .ok_or_else(|| invalid(format!("unknown tool rule tag {name}")))?;
                ids.extend(members.iter().copied());
            } else {
                ids.insert(
                    blocks
                        .id(name)
                        .ok_or_else(|| invalid(format!("unknown tool rule block {name}")))?,
                );
            }
            Ok(())
        };
        match self {
            Self::One(name) => add(name)?,
            Self::Many(names) => {
                for name in names {
                    add(name)?;
                }
            }
        }
        Ok(ids)
    }
}

#[derive(Debug, serde::Deserialize)]
struct RawTool {
    rules: Vec<RawRule>,
    #[serde(default = "default_mining_speed")]
    default_mining_speed: f32,
}

const fn default_mining_speed() -> f32 {
    1.0
}

struct ItemEntry {
    max_stack_size: u16,
    max_damage: Option<u32>,
    components: BTreeMap<String, Value>,
    tool: Option<ToolProfile>,
}

pub(super) struct Items {
    registry: Registry,
    entries: Vec<ItemEntry>,
}

impl Items {
    pub(super) fn load(
        reports: &Path,
        registry: Registry,
        blocks: &Registry,
        tags: &BlockTags,
    ) -> Result<Self, OfficialError> {
        let directory = reports.join("minecraft/components/item");
        let mut sorted = registry.names().to_vec();
        sorted.sort_unstable();
        let mut digest = Sha256::new();
        let mut indexed = BTreeMap::new();
        for name in sorted {
            let path = name
                .strip_prefix("minecraft:")
                .ok_or_else(|| invalid(format!("unexpected official item namespace: {name}")))?;
            let filename = format!("{path}.json");
            let bytes = read_file(&directory.join(&filename))?;
            digest.update(filename.as_bytes());
            digest.update([0]);
            digest.update(Sha256::digest(&bytes));
            let raw: RawItem = parse_json(&filename, &bytes)?;
            let id = registry
                .id(&name)
                .ok_or_else(|| invalid("missing official item ID"))?;
            indexed.insert(id, ItemEntry::parse(path, raw, blocks, tags)?);
        }
        if hex::encode(digest.finalize()) != ITEM_COMPONENTS_SHA {
            return Err(invalid("official item components digest mismatch"));
        }
        Ok(Self {
            registry,
            entries: indexed.into_values().collect(),
        })
    }

    pub(super) fn id(&self, name: &str) -> Option<ItemId> {
        self.registry.id(name).map(ItemId)
    }
    pub(super) fn name(&self, id: ItemId) -> Option<&str> {
        self.registry.name(id.0)
    }
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
    pub(super) fn max_stack(&self, id: ItemId) -> Option<u16> {
        Some(self.entries.get(id.0 as usize)?.max_stack_size)
    }
    pub(super) fn max_damage(&self, id: ItemId) -> Option<u32> {
        self.entries.get(id.0 as usize)?.max_damage
    }
    pub(super) fn components(&self, id: ItemId) -> Option<&BTreeMap<String, Value>> {
        Some(&self.entries.get(id.0 as usize)?.components)
    }
    pub(super) fn tool(&self, id: ItemId) -> Option<&ToolProfile> {
        self.entries.get(id.0 as usize)?.tool.as_ref()
    }
}

impl ItemEntry {
    fn parse(
        name: &str,
        raw: RawItem,
        blocks: &Registry,
        tags: &BlockTags,
    ) -> Result<Self, OfficialError> {
        let max_stack_size = raw
            .components
            .get("minecraft:max_stack_size")
            .and_then(Value::as_u64)
            .and_then(|value| u16::try_from(value).ok())
            .filter(|value| *value > 0)
            .ok_or_else(|| invalid(format!("missing/invalid max stack size for {name}")))?;
        let max_damage = raw
            .components
            .get("minecraft:max_damage")
            .map(|value| {
                value
                    .as_u64()
                    .and_then(|value| u32::try_from(value).ok())
                    .filter(|value| *value > 0)
                    .ok_or_else(|| invalid(format!("invalid max damage for {name}")))
            })
            .transpose()?;
        let tool = raw
            .components
            .get("minecraft:tool")
            .map(|value| {
                let tool: RawTool = serde_json::from_value(value.clone())
                    .map_err(|e| invalid(format!("invalid tool data for {name}: {e}")))?;
                ToolProfile::parse(name, tool, blocks, tags)
            })
            .transpose()?
            .flatten();
        Ok(Self {
            max_stack_size,
            max_damage,
            components: raw.components,
            tool,
        })
    }
}

impl ToolProfile {
    fn parse(
        name: &str,
        raw: RawTool,
        blocks: &Registry,
        tags: &BlockTags,
    ) -> Result<Option<Self>, OfficialError> {
        let known = [
            ("pickaxe", ToolKind::Pickaxe),
            ("axe", ToolKind::Axe),
            ("shovel", ToolKind::Shovel),
            ("hoe", ToolKind::Hoe),
            ("sword", ToolKind::Sword),
        ];
        let (material, kind, efficient_tag) = if name == "shears" {
            (None, ToolKind::Shears, None)
        } else if let Some((material, suffix)) = name.rsplit_once('_') {
            let Some((_, kind)) = known.into_iter().find(|(s, _)| *s == suffix) else {
                // Retain the full raw components for non-standard tools (e.g. trident).
                return Ok(None);
            };
            (
                Some(Material::from_official_name(material)?),
                kind,
                Some(format!("#minecraft:mineable/{suffix}")),
            )
        } else {
            return Ok(None);
        };
        if !raw.default_mining_speed.is_finite()
            || raw.default_mining_speed <= 0.0
            || raw.rules.iter().any(|r| {
                r.speed
                    .is_some_and(|speed| !speed.is_finite() || speed <= 0.0)
            })
        {
            return Err(invalid(format!("invalid mining speed for {name}")));
        }
        // Sword/shears rules have several speeds. Nominal speed denotes the
        // first matching explicit speed; actual block speeds use ordered rules.
        let nominal_speed = if matches!(kind, ToolKind::Sword | ToolKind::Shears) {
            raw.rules
                .iter()
                .find_map(|rule| rule.speed)
                .ok_or_else(|| invalid(format!("no explicit tool speed for {name}")))?
        } else {
            let efficient_tag = efficient_tag.ok_or_else(|| invalid("missing tool category"))?;
            raw.rules
                .iter()
                .find_map(|rule| match &rule.blocks {
                    BlockSelector::One(tag) if *tag == efficient_tag => rule.speed,
                    _ => None,
                })
                .ok_or_else(|| invalid(format!("no official category speed for {name}")))?
        };
        let rules = raw
            .rules
            .into_iter()
            .map(|rule| {
                Ok(ToolRule {
                    blocks: rule.blocks.compile(blocks, tags)?,
                    speed: rule.speed,
                    correct_for_drops: rule.correct_for_drops,
                })
            })
            .collect::<Result<Vec<_>, OfficialError>>()?;
        Ok(Some(Self {
            kind,
            material,
            nominal_speed,
            default_speed: raw.default_mining_speed,
            rules,
        }))
    }

    pub(super) fn speed(&self, block: u32) -> f32 {
        self.rules
            .iter()
            .find_map(|rule| {
                if rule.blocks.contains(&block) {
                    rule.speed
                } else {
                    None
                }
            })
            .unwrap_or(self.default_speed)
    }

    pub(super) fn correct_for_drops(&self, block: u32) -> bool {
        self.rules
            .iter()
            .find_map(|rule| {
                if rule.blocks.contains(&block) {
                    rule.correct_for_drops
                } else {
                    None
                }
            })
            .unwrap_or(false)
    }
}
