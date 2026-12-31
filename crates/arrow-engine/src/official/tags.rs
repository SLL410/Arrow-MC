//! Resolves the official block tag graph during startup; runtime reads are immutable.
use super::{Registry, OfficialError, invalid, jar_reader::Jar, parse_json};
use std::collections::{BTreeMap, BTreeSet};

const PREFIX: &str = "data/minecraft/tags/block/";

#[derive(serde::Deserialize)]
struct RawTag {
    values: Vec<String>,
}

pub(super) struct BlockTags(BTreeMap<String, BTreeSet<u32>>);

impl BlockTags {
    pub(super) fn load(jar: &Jar<'_>, blocks: &Registry) -> Result<Self, OfficialError> {
        let mut raw = BTreeMap::new();
        for path in jar.names() {
            let Some(name) = path.strip_prefix(PREFIX).and_then(|path| path.strip_suffix(".json")) else { continue };
            let data: RawTag = parse_json(path, &jar.read(path, 4 * 1024 * 1024)?)?;
            raw.insert(format!("minecraft:{name}"), data.values);
        }
        if raw.is_empty() {
            return Err(invalid("missing official block tags"));
        }
        let mut compiled = BTreeMap::new();
        for name in raw.keys() {
            resolve(name, &raw, blocks, &mut BTreeSet::new(), &mut compiled)?;
        }
        for required in ["mineable/pickaxe", "mineable/axe", "mineable/shovel", "mineable/hoe", "needs_stone_tool", "needs_iron_tool", "needs_diamond_tool"] {
            if !compiled.contains_key(&format!("minecraft:{required}")) {
                return Err(invalid(format!("missing required block tag: {required}")));
            }
        }
        Ok(Self(compiled))
    }

    pub(super) fn contains(&self, tag: &str, block: u32) -> bool {
        let tag = tag.strip_prefix('#').unwrap_or(tag);
        super::with_namespace(tag, |name| self.0.get(name).is_some_and(|set| set.contains(&block)))
    }

    pub(super) fn members(&self, tag: &str) -> Option<&BTreeSet<u32>> {
        self.0.get(tag.strip_prefix('#').unwrap_or(tag))
    }

    pub(super) fn len(&self) -> usize { self.0.len() }
}

fn resolve(
    name: &str, raw: &BTreeMap<String, Vec<String>>, blocks: &Registry,
    visiting: &mut BTreeSet<String>, compiled: &mut BTreeMap<String, BTreeSet<u32>>,
) -> Result<(), OfficialError> {
    if compiled.contains_key(name) { return Ok(()); }
    if !visiting.insert(name.to_string()) {
        return Err(invalid(format!("cyclic official block tag: {name}")));
    }
    let values = raw.get(name).ok_or_else(|| invalid(format!("missing referenced block tag: {name}")))?;
    let mut ids = BTreeSet::new();
    for value in values {
        if let Some(reference) = value.strip_prefix('#') {
            resolve(reference, raw, blocks, visiting, compiled)?;
            ids.extend(compiled.get(reference).ok_or_else(|| invalid("unresolved block tag"))?);
        } else {
            ids.insert(blocks.id(value).ok_or_else(|| invalid(format!("unknown block {value} in tag {name}")))?);
        }
    }
    visiting.remove(name);
    compiled.insert(name.to_owned(), ids);
    Ok(())
}
