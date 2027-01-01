//! Startup asset verification, registry construction and immutable data views.

use arrow_game::types::{
    BlockId, BlockStateId, EnchantId, EntityTypeId, ItemId, ItemRead, MobEffectId, ToolInfo,
    ToolKind, ToolTier,
};
use arrow_protocol::packets::config::{KnownPack, RegistryData, UpdateEnabledFeatures, UpdateTags};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use super::{
    BlockTransform, NameResolution, OfficialData, OfficialError,
    block_entities::BlockEntities,
    blocks::{Blocks, Transforms},
    config::ConfigData,
    furnace::FurnaceData,
    items::{Items, Material},
    jar_reader::Jar,
    loot::LootTables,
    tags::{BlockTags, ItemTags},
};

// Exact MC 26.3 server and generated report bytes verified by project bootstrap.
pub(super) const SERVER_SHA: &str =
    "d052f14d7a173734fba553711e5b570162e2f2a313267ee31a21b975a679be64";
const INNER_SHA: &str = "a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6";
const BLOCKS_SHA: &str = "7a0de8aaf7b04d00c40b8ffdc4cfe75184cff2e821d336a020573201867105a4";
const REGISTRIES_SHA: &str = "51f62d56f8bd0e9134ee88dd9226b64e9e56cf6a32377540d44291bf47ecdac6";
pub(super) const PACKETS_SHA: &str =
    "2f0486311f18b7d3ec232028f3bff82c657d2f0240d2d65a3df40408db926886";

pub(super) fn invalid(message: impl Into<String>) -> OfficialError {
    OfficialError::Invalid(message.into())
}

pub(super) fn read_file(path: &Path) -> Result<Vec<u8>, OfficialError> {
    fs::read(path).map_err(|source| OfficialError::Read {
        path: path.to_owned(),
        source,
    })
}
pub(super) fn validate_hash(name: &str, bytes: &[u8], expected: &str) -> Result<(), OfficialError> {
    if hex::encode(Sha256::digest(bytes)) != expected {
        return Err(invalid(format!("{name} SHA-256 mismatch")));
    }
    Ok(())
}
fn read_verified(path: &Path, expected: &str) -> Result<Vec<u8>, OfficialError> {
    let bytes = read_file(path)?;
    validate_hash(&path.display().to_string(), &bytes, expected)?;
    Ok(bytes)
}

/// An explicit capture override never silently falls back on failure. An
/// absent repo-root asset may use the build checkout's protected asset.
fn capture_path(root: &Path) -> Result<PathBuf, OfficialError> {
    if let Some(path) = std::env::var_os("ARROW_OFFICIAL_CONFIG_CAPTURE") {
        return Ok(PathBuf::from(path));
    }
    const RELATIVE_PATH: &str = "abi/official_26_3_config_capture.json.gz";
    let candidate = root.join(RELATIVE_PATH);
    if candidate
        .try_exists()
        .map_err(|source| OfficialError::Read {
            path: candidate.clone(),
            source,
        })?
    {
        Ok(candidate)
    } else {
        Ok(Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(RELATIVE_PATH))
    }
}

pub(super) fn parse_json<T: DeserializeOwned>(
    name: &str,
    bytes: &[u8],
) -> Result<T, OfficialError> {
    serde_json::from_slice(bytes).map_err(|e| invalid(format!("malformed {name}: {e}")))
}

pub(super) fn with_namespace<T>(name: &str, f: impl FnOnce(&str) -> T) -> T {
    if name.contains(':') {
        f(name)
    } else {
        f(&format!("minecraft:{name}"))
    }
}

#[derive(Deserialize)]
pub(super) struct ProtocolId {
    pub(super) protocol_id: u32,
}

#[derive(Deserialize)]
pub(super) struct RegistryReport {
    pub(super) entries: BTreeMap<String, ProtocolId>,
}

#[derive(Deserialize)]
struct OverworldNoiseSettings {
    sea_level: i32,
}

pub(super) struct Registry {
    by_name: BTreeMap<String, u32>,
    names: Vec<String>,
}

impl Registry {
    fn load(
        name: &str,
        reports: &mut BTreeMap<String, RegistryReport>,
    ) -> Result<Self, OfficialError> {
        let report = reports
            .remove(name)
            .ok_or_else(|| invalid(format!("missing registry: {name}")))?;
        let by_name = report
            .entries
            .into_iter()
            .map(|(name, entry)| (name, entry.protocol_id))
            .collect::<BTreeMap<_, _>>();
        let mut by_id = BTreeMap::new();
        for (entry, id) in &by_name {
            if by_id.insert(*id, entry.clone()).is_some() {
                return Err(invalid(format!("duplicate protocol ID in {name}: {id}")));
            }
        }
        if by_id.is_empty() || by_id.keys().copied().ne(0..by_name.len() as u32) {
            return Err(invalid(format!("non-dense/empty registry: {name}")));
        }
        Ok(Self {
            by_name,
            names: by_id.into_values().collect(),
        })
    }

    pub(super) fn id(&self, name: &str) -> Option<u32> {
        with_namespace(name, |name| self.by_name.get(name).copied())
    }
    pub(super) fn name(&self, id: u32) -> Option<&str> {
        self.names.get(id as usize).map(String::as_str)
    }
    pub(super) fn names(&self) -> &[String] {
        &self.names
    }
    pub(super) fn len(&self) -> usize {
        self.names.len()
    }
}

pub(super) type PacketReport = BTreeMap<String, BTreeMap<String, BTreeMap<String, ProtocolId>>>;

fn load_packets(bytes: &[u8]) -> Result<PacketReport, OfficialError> {
    let packets: PacketReport = parse_json("packets.json", bytes)?;
    let expected_states = ["configuration", "handshake", "login", "play", "status"]
        .into_iter()
        .collect::<BTreeSet<_>>();
    if packets.keys().map(String::as_str).collect::<BTreeSet<_>>() != expected_states {
        return Err(invalid("packet report has missing/unknown protocol phases"));
    }
    for (phase, directions) in &packets {
        if directions.is_empty() {
            return Err(invalid(format!("empty packet phase: {phase}")));
        }
        for (direction, entries) in directions {
            let ids = entries
                .values()
                .map(|id| id.protocol_id)
                .collect::<BTreeSet<_>>();
            if !matches!(direction.as_str(), "serverbound" | "clientbound")
                || ids.is_empty()
                || ids.len() != entries.len()
                || ids.iter().copied().ne(0..entries.len() as u32)
            {
                return Err(invalid(format!(
                    "invalid packet IDs in {phase}/{direction}"
                )));
            }
        }
    }
    Ok(packets)
}

fn resolved<T>(name: &str, value: Option<T>) -> NameResolution<T> {
    value.map_or_else(
        || NameResolution::Unknown(name.to_owned()),
        NameResolution::Known,
    )
}

impl OfficialData {
    /// Load an explicit generated directory (server.jar and reports/).
    pub fn load(generated_dir: impl AsRef<Path>) -> Result<Self, OfficialError> {
        let generated = generated_dir.as_ref();
        Self::load_paths(
            generated,
            &generated.join("reports"),
            generated.parent().unwrap_or_else(|| Path::new(".")),
        )
    }

    /// Resolve a single startup asset location. Explicit paths never silently
    /// fall back on failure; ARROW_REPORTS_DIR overrides the report directory.
    pub fn load_from_env_or_root(root: impl AsRef<Path>) -> Result<Self, OfficialError> {
        let root = root.as_ref();
        let generated = std::env::var_os("ARROW_OFFICIAL_GENERATED")
            .map_or_else(|| root.join("generated"), PathBuf::from);
        let reports = std::env::var_os("ARROW_REPORTS_DIR")
            .map_or_else(|| generated.join("reports"), PathBuf::from);
        Self::load_paths(&generated, &reports, root)
    }

    fn load_paths(generated: &Path, reports: &Path, root: &Path) -> Result<Self, OfficialError> {
        let outer_bytes = read_verified(&generated.join("server.jar"), SERVER_SHA)?;
        let outer = Jar::parse(&outer_bytes)?;
        let inner_bytes = outer.read("META-INF/versions/26.3/server-26.3.jar", 96 * 1024 * 1024)?;
        validate_hash("nested 26.3 server.jar", &inner_bytes, INNER_SHA)?;
        let jar = Jar::parse(&inner_bytes)?;
        let overworld_settings = "data/minecraft/worldgen/noise_settings/overworld.json";
        let OverworldNoiseSettings {
            sea_level: overworld_sea_level,
        } = parse_json(
            overworld_settings,
            &jar.read(overworld_settings, 1024 * 1024)?,
        )?;

        let registry_bytes = read_verified(&reports.join("registries.json"), REGISTRIES_SHA)?;
        let mut registries: BTreeMap<String, RegistryReport> =
            parse_json("registries.json", &registry_bytes)?;
        let configuration = ConfigData::load(&capture_path(root)?, &jar, &registries)?;
        let block_registry = Registry::load("minecraft:block", &mut registries)?;
        let item_registry = Registry::load("minecraft:item", &mut registries)?;
        let effects = Registry::load("minecraft:mob_effect", &mut registries)?;
        let entities = Registry::load("minecraft:entity_type", &mut registries)?;
        let block_entity_types = Registry::load("minecraft:block_entity_type", &mut registries)?;
        if effects.len() > usize::from(u16::MAX) + 1 || entities.len() > usize::from(u16::MAX) + 1 {
            return Err(invalid("official effect/entity IDs exceed newtype range"));
        }
        let tags = BlockTags::load(&jar, &block_registry)?;
        let item_tags = ItemTags::load(&jar, &item_registry)?;
        let wire_tags = &configuration.tags.registries;
        if !wire_tags
            .iter()
            .find(|r| r.registry_id.as_str() == "minecraft:block")
            .is_some_and(|r| tags.matches_wire(r))
            || !wire_tags
                .iter()
                .find(|r| r.registry_id.as_str() == "minecraft:item")
                .is_some_and(|r| item_tags.matches_wire(r))
        {
            return Err(invalid(
                "official JAR and configuration wire block/item tags differ",
            ));
        }
        let loot = LootTables::load(&jar, &block_registry)?;
        let blocks_bytes = read_verified(&reports.join("blocks.json"), BLOCKS_SHA)?;
        let blocks_report_sha256 = Sha256::digest(&blocks_bytes).into();
        let blocks = Blocks::load(&blocks_bytes, block_registry, &tags)?;
        let block_entities = BlockEntities::load(block_entity_types, &blocks)?;
        let items = Items::load(reports, item_registry, blocks.registry(), &tags)?;
        let furnace = FurnaceData::load(&jar, &items, &item_tags, &blocks)?;
        let transforms = Transforms::load(&jar, &blocks, &tags)?;
        let packets = load_packets(&read_verified(&reports.join("packets.json"), PACKETS_SHA)?)?;
        Ok(Self {
            blocks,
            blocks_report_sha256,
            items,
            furnace,
            effects,
            entities,
            block_entities,
            tags,
            item_tags,
            configuration,
            loot,
            packets,
            transforms,
            overworld_sea_level,
        })
    }

    /// SHA-256 of the exact verified blocks.json bytes used for this instance.
    pub fn blocks_report_sha256(&self) -> [u8; 32] {
        self.blocks_report_sha256
    }

    pub fn block_by_name(&self, name: &str) -> Option<BlockId> {
        self.blocks.id(name)
    }
    pub fn block_name(&self, id: BlockId) -> Option<&str> {
        self.blocks.name(id)
    }
    pub fn block_slipperiness(&self, block: BlockId) -> Option<f64> {
        self.blocks.slipperiness(block).map(f64::from)
    }

    /// Namespace defaults to minecraft. Omitted properties retain default values.
    /// Unknown names, malformed brackets, duplicate or invalid properties fail.
    pub fn block_state_by_name(&self, name: &str) -> Option<BlockStateId> {
        let Some((base, tail)) = name.split_once('[') else {
            return self.blocks.default_state(self.block_by_name(name)?);
        };
        let block = self.block_by_name(base)?;
        let specs = tail.strip_suffix(']')?;
        let mut properties = self
            .blocks
            .properties(self.blocks.default_state(block)?)?
            .clone();
        let mut seen = BTreeSet::new();
        if !specs.is_empty() {
            for spec in specs.split(',') {
                let (key, value) = spec.split_once('=')?;
                if value.is_empty() || !seen.insert(key) || !properties.contains_key(key) {
                    return None;
                }
                properties.insert(key.to_owned(), value.to_owned());
            }
        }
        self.blocks.state_for(block, &properties)
    }

    pub fn block_state_by_properties(
        &self,
        block: BlockId,
        properties: &BTreeMap<String, String>,
    ) -> Option<BlockStateId> {
        self.blocks.state_for(block, properties)
    }
    pub fn block_state_properties(&self, state: BlockStateId) -> Option<&BTreeMap<String, String>> {
        self.blocks.properties(state)
    }
    pub fn block_requires_correct_tool(&self, state: BlockStateId) -> Option<bool> {
        self.blocks.correct_tool_required(state)
    }
    pub fn item_by_name(&self, name: &str) -> Option<ItemId> {
        self.items.id(name)
    }
    pub fn item_name(&self, id: ItemId) -> Option<&str> {
        self.items.name(id)
    }
    pub fn item_components(&self, id: ItemId) -> Option<&BTreeMap<String, Value>> {
        self.items.components(id)
    }

    pub fn effect_by_name(&self, name: &str) -> Option<MobEffectId> {
        self.effects
            .id(name)
            .and_then(|id| u16::try_from(id).ok())
            .map(MobEffectId)
    }
    pub fn effect_name(&self, id: MobEffectId) -> Option<&str> {
        self.effects.name(u32::from(id.0))
    }
    pub fn entity_by_name(&self, name: &str) -> Option<EntityTypeId> {
        self.entities
            .id(name)
            .and_then(|id| u16::try_from(id).ok())
            .map(EntityTypeId)
    }
    pub fn entity_name(&self, id: EntityTypeId) -> Option<&str> {
        self.entities.name(u32::from(id.0))
    }

    pub fn resolve_block_state(&self, name: &str) -> NameResolution<BlockStateId> {
        resolved(name, self.block_state_by_name(name))
    }
    pub fn resolve_item(&self, name: &str) -> NameResolution<ItemId> {
        resolved(name, self.item_by_name(name))
    }
    pub fn resolve_effect(&self, name: &str) -> NameResolution<MobEffectId> {
        resolved(name, self.effect_by_name(name))
    }
    pub fn resolve_entity(&self, name: &str) -> NameResolution<EntityTypeId> {
        resolved(name, self.entity_by_name(name))
    }

    pub fn tag_contains(&self, tag: &str, block: BlockId) -> bool {
        self.tags.contains(tag, block.0)
    }

    /// Exact official 26.3 nonzero-XP set. Unknown IDs return false; an
    /// admission caller must separately validate block_name before mining.
    pub fn block_drops_experience(&self, block: BlockId) -> bool {
        self.blocks.drops_experience(block)
    }

    /// A known item and known tag return actual membership. Unknown item or
    /// tag returns None, not a guessed absence.
    pub fn item_tag_contains(&self, tag: &str, item: ItemId) -> Option<bool> {
        self.items.name(item)?;
        self.item_tags.contains(tag, item.0)
    }

    /// The complete ordered official RegistryData packets (all entry data
    /// present). Entry index is the dynamic protocol ID; no guessed elision.
    pub fn config_registries(&self) -> &[RegistryData] {
        &self.configuration.registries
    }
    pub fn config_tags(&self) -> &UpdateTags {
        &self.configuration.tags
    }
    pub fn enabled_features(&self) -> &UpdateEnabledFeatures {
        &self.configuration.features
    }
    pub fn known_packs_offered(&self) -> &[KnownPack] {
        &self.configuration.known_packs
    }

    /// Original payload bytes excluding the packet ID/framing, exactly in
    /// config_registries order. Full empty-known-pack payloads are never elided.
    pub fn config_registry_wire_payloads(&self) -> &[Vec<u8>] {
        &self.configuration.registry_payloads
    }
    pub fn config_tags_wire_payloads(&self) -> &[Vec<u8>] {
        &self.configuration.tags_payloads
    }
    pub fn enabled_features_wire_payload(&self) -> &[u8] {
        &self.configuration.features_payload
    }

    pub fn biome_id(&self, name: &str) -> Option<u32> {
        self.configuration
            .entry_id("minecraft:worldgen/biome", name)
    }
    pub fn biome_by_name(&self, name: &str) -> Option<i32> {
        self.biome_id(name).and_then(|id| i32::try_from(id).ok())
    }
    pub fn biome_registry_size(&self) -> usize {
        self.configuration.registry_size("minecraft:worldgen/biome")
    }

    /// Official overworld noise-settings sea level, loaded from the pinned JAR.
    pub fn overworld_sea_level(&self) -> i32 {
        self.overworld_sea_level
    }
    pub fn dimension_type_by_name(&self, name: &str) -> Option<i32> {
        self.configuration
            .entry_id("minecraft:dimension_type", name)
            .and_then(|id| i32::try_from(id).ok())
    }
    pub fn enchantment_by_name(&self, name: &str) -> Option<EnchantId> {
        self.configuration
            .entry_id("minecraft:enchantment", name)
            .and_then(|id| u16::try_from(id).ok())
            .map(EnchantId)
    }

    pub fn block_loot(&self, block: BlockId) -> Option<&Value> {
        self.loot.get(block.0)
    }

    pub fn tool_speed_for(&self, item: ItemId, state: BlockStateId) -> Option<f32> {
        self.items.name(item)?;
        let block = self.blocks.block_id(state)?;
        Some(
            self.items
                .tool(item)
                .map_or(1.0, |profile| profile.speed(block.0)),
        )
    }

    pub fn tool_correct_for_drops(&self, item: ItemId, state: BlockStateId) -> Option<bool> {
        self.items.name(item)?;
        let block = self.blocks.block_id(state)?;
        Some(
            self.items
                .tool(item)
                .is_some_and(|profile| profile.correct_for_drops(block.0)),
        )
    }
    pub fn packet_id(&self, phase: &str, direction: &str, name: &str) -> Option<u32> {
        let entries = self.packets.get(phase)?.get(direction)?;
        with_namespace(name, |name| {
            entries.get(name).map(|entry| entry.protocol_id)
        })
    }

    /// Authoritative transformation proposal; transaction/neighbor/drop
    /// effects are handled by game rules and the engine commit owner.
    pub fn block_transform(&self, kind: ToolKind, state: BlockStateId) -> Option<&BlockTransform> {
        self.transforms.lookup(kind, state)
    }

    pub fn block_count(&self) -> usize {
        self.blocks.block_count()
    }
    pub fn state_count(&self) -> usize {
        self.blocks.state_count()
    }
    pub fn item_count(&self) -> usize {
        self.items.len()
    }
    pub fn effect_count(&self) -> usize {
        self.effects.len()
    }
    pub fn entity_count(&self) -> usize {
        self.entities.len()
    }
    pub fn block_tag_count(&self) -> usize {
        self.tags.len()
    }
    pub fn block_loot_count(&self) -> usize {
        self.loot.len()
    }
}

impl ItemRead for OfficialData {
    fn tool_info(&self, item: ItemId) -> Option<ToolInfo> {
        let profile = self.items.tool(item)?;
        let tier = profile.material.map(|material| match material {
            Material::Wood => ToolTier::Wood,
            Material::Stone => ToolTier::Stone,
            Material::Copper => ToolTier::Copper,
            Material::Iron => ToolTier::Iron,
            Material::Diamond => ToolTier::Diamond,
            Material::Netherite => ToolTier::Netherite,
            Material::Gold => ToolTier::Gold,
        });
        Some(ToolInfo {
            kind: profile.kind,
            tier,
            speed: profile.nominal_speed,
        })
    }
    fn max_stack_size(&self, item: ItemId) -> Option<u16> {
        self.items.max_stack(item)
    }
    fn max_damage(&self, item: ItemId) -> Option<u32> {
        self.items.max_damage(item)
    }
    fn block_id(&self, state: BlockStateId) -> Option<BlockId> {
        self.blocks.block_id(state)
    }
    fn block_hardness(&self, state: BlockStateId) -> Option<f32> {
        self.blocks.hardness(state)
    }
    fn block_preferred_tool(&self, state: BlockStateId) -> Option<ToolKind> {
        self.blocks.preferred(state)
    }
    fn block_required_tier(&self, state: BlockStateId) -> Option<ToolTier> {
        self.blocks.required_tier(state)
    }
}
