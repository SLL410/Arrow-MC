//! Resolves the official block and item tag graphs during startup; reads are immutable.
use super::{OfficialError, Registry, invalid, jar_reader::Jar, parse_json};
use arrow_protocol::packets::config::RegistryTags;
use std::collections::{BTreeMap, BTreeSet};

const BLOCK_PREFIX: &str = "data/minecraft/tags/block/";
const ITEM_PREFIX: &str = "data/minecraft/tags/item/";

type ResolvedTags = BTreeMap<String, BTreeSet<u32>>;

#[derive(serde::Deserialize)]
struct RawTag {
    values: Vec<String>,
}

pub(super) struct BlockTags(ResolvedTags);

impl BlockTags {
    pub(super) fn load(jar: &Jar<'_>, blocks: &Registry) -> Result<Self, OfficialError> {
        let compiled = load_graph(jar, BLOCK_PREFIX, blocks, "block")?;
        for required in [
            "mineable/pickaxe",
            "mineable/axe",
            "mineable/shovel",
            "mineable/hoe",
            "needs_stone_tool",
            "needs_iron_tool",
            "needs_diamond_tool",
        ] {
            if !compiled.contains_key(&format!("minecraft:{required}")) {
                return Err(invalid(format!("missing required block tag: {required}")));
            }
        }
        Ok(Self(compiled))
    }

    pub(super) fn contains(&self, tag: &str, block: u32) -> bool {
        let tag = tag.strip_prefix('#').unwrap_or(tag);
        super::with_namespace(tag, |name| {
            self.0.get(name).is_some_and(|set| set.contains(&block))
        })
    }

    pub(super) fn members(&self, tag: &str) -> Option<&BTreeSet<u32>> {
        self.0.get(tag.strip_prefix('#').unwrap_or(tag))
    }

    pub(super) fn len(&self) -> usize {
        self.0.len()
    }

    pub(super) fn matches_wire(&self, wire: &RegistryTags) -> bool {
        matches_wire(&self.0, wire)
    }
}

pub(super) struct ItemTags(ResolvedTags);

impl ItemTags {
    pub(super) fn load(jar: &Jar<'_>, items: &Registry) -> Result<Self, OfficialError> {
        let compiled = load_graph(jar, ITEM_PREFIX, items, "item")?;
        if !compiled.contains_key("minecraft:enchantable/armor") {
            return Err(invalid(
                "missing official item tag minecraft:enchantable/armor",
            ));
        }
        Ok(Self(compiled))
    }

    pub(super) fn contains(&self, tag: &str, item: u32) -> Option<bool> {
        let tag = tag.strip_prefix('#').unwrap_or(tag);
        super::with_namespace(tag, |name| self.0.get(name).map(|set| set.contains(&item)))
    }

    pub(super) fn matches_wire(&self, wire: &RegistryTags) -> bool {
        matches_wire(&self.0, wire)
    }
}

/// The independently resolved pinned JAR graph must agree with the captured
/// official wire tag membership, not merely with a matching tag count.
fn matches_wire(graph: &ResolvedTags, wire: &RegistryTags) -> bool {
    graph.len() == wire.tags.len()
        && wire.tags.iter().all(|tag| {
            graph.get(tag.name.as_str()).is_some_and(|members| {
                members.len() == tag.entries.len()
                    && tag
                        .entries
                        .iter()
                        .all(|&id| u32::try_from(id).is_ok_and(|id| members.contains(&id)))
            })
        })
}

fn load_graph(
    jar: &Jar<'_>,
    prefix: &str,
    registry: &Registry,
    kind: &str,
) -> Result<ResolvedTags, OfficialError> {
    let mut raw = BTreeMap::new();
    for path in jar.names() {
        let Some(name) = path
            .strip_prefix(prefix)
            .and_then(|path| path.strip_suffix(".json"))
        else {
            continue;
        };
        let data: RawTag = parse_json(path, &jar.read(path, 4 * 1024 * 1024)?)?;
        if raw
            .insert(format!("minecraft:{name}"), data.values)
            .is_some()
        {
            return Err(invalid(format!("duplicate official {kind} tag {name}")));
        }
    }
    if raw.is_empty() {
        return Err(invalid(format!("missing official {kind} tags")));
    }
    let mut compiled = BTreeMap::new();
    for name in raw.keys() {
        resolve(
            name,
            &raw,
            registry,
            kind,
            &mut BTreeSet::new(),
            &mut compiled,
        )?;
    }
    Ok(compiled)
}

fn resolve(
    name: &str,
    raw: &BTreeMap<String, Vec<String>>,
    registry: &Registry,
    kind: &str,
    visiting: &mut BTreeSet<String>,
    compiled: &mut ResolvedTags,
) -> Result<(), OfficialError> {
    if compiled.contains_key(name) {
        return Ok(());
    }
    if !visiting.insert(name.to_string()) {
        return Err(invalid(format!("cyclic official {kind} tag: {name}")));
    }
    let values = raw
        .get(name)
        .ok_or_else(|| invalid(format!("missing referenced {kind} tag: {name}")))?;
    let mut ids = BTreeSet::new();
    for value in values {
        if let Some(reference) = value.strip_prefix('#') {
            resolve(reference, raw, registry, kind, visiting, compiled)?;
            ids.extend(
                compiled
                    .get(reference)
                    .ok_or_else(|| invalid(format!("unresolved {kind} tag")))?,
            );
        } else {
            ids.insert(
                registry
                    .id(value)
                    .ok_or_else(|| invalid(format!("unknown {kind} {value} in tag {name}")))?,
            );
        }
    }
    visiting.remove(name);
    compiled.insert(name.to_owned(), ids);
    Ok(())
}
