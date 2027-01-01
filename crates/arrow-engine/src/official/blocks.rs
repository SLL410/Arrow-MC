//! Registry-indexed state metadata and property lookup (official 26.3 reports).
use super::tags::BlockTags;
use super::{OfficialError, Registry, invalid, parse_json};
use arrow_game::types::{BlockId, BlockStateId, ToolKind, ToolTier};
use arrow_world::block_props::official_block_physics_26_3;
use std::collections::{BTreeMap, BTreeSet};

type Properties = BTreeMap<String, String>;

// Exact nonzero-XP block registrations verified against MC 26.3 Blocks.class
// (R-209, pinned server JAR). Resolve names to real BlockIds at startup; no
// numeric constants or ore-suffix heuristics. N2 refuses these breaks.
const XP_BLOCK_NAMES: [&str; 18] = [
    "coal_ore",
    "deepslate_coal_ore",
    "diamond_ore",
    "deepslate_diamond_ore",
    "emerald_ore",
    "deepslate_emerald_ore",
    "lapis_ore",
    "deepslate_lapis_ore",
    "nether_gold_ore",
    "nether_quartz_ore",
    "redstone_ore",
    "deepslate_redstone_ore",
    "spawner",
    "sculk",
    "sculk_catalyst",
    "sculk_sensor",
    "calibrated_sculk_sensor",
    "sculk_shrieker",
];

// Pinned MC 26.3 BlockBehaviour.Properties constructor defaults to
// BlockStateBase.isCollisionShapeFullBlock; these are the explicit NEVER and
// ALWAYS overrides from Blocks.class (including registration helper families).
// Cached states use the actual pinned Java collision-full flag, not sturdy faces.
// The only uncached default-predicate states are shulker boxes (animation needs
// their live BE); the other uncached states belong to explicit NEVER overrides.
const CONDUCTOR_NEVER: &[&str] = &[
    "acacia_leaves",
    "azalea_leaves",
    "bamboo",
    "beacon",
    "birch_leaves",
    "black_stained_glass",
    "blue_stained_glass",
    "brown_stained_glass",
    "cherry_leaves",
    "chorus_flower",
    "copper_bulb",
    "copper_grate",
    "cyan_stained_glass",
    "dark_oak_leaves",
    "exposed_copper_bulb",
    "exposed_copper_grate",
    "flowering_azalea_leaves",
    "frosted_ice",
    "glass",
    "glowstone",
    "gray_stained_glass",
    "green_stained_glass",
    "ice",
    "jungle_leaves",
    "light_blue_stained_glass",
    "light_gray_stained_glass",
    "lime_stained_glass",
    "magenta_stained_glass",
    "mangrove_leaves",
    "moving_piston",
    "oak_leaves",
    "observer",
    "orange_poplar_leaves",
    "orange_stained_glass",
    "oxidized_copper_bulb",
    "oxidized_copper_grate",
    "pale_oak_leaves",
    "pink_stained_glass",
    "piston",
    "pointed_dripstone",
    "powder_snow",
    "purple_stained_glass",
    "red_poplar_leaves",
    "red_stained_glass",
    "redstone_block",
    "scaffolding",
    "sea_lantern",
    "spruce_leaves",
    "sticky_piston",
    "sulfur_spike",
    "tinted_glass",
    "tnt",
    "waxed_copper_bulb",
    "waxed_copper_grate",
    "waxed_exposed_copper_bulb",
    "waxed_exposed_copper_grate",
    "waxed_oxidized_copper_bulb",
    "waxed_oxidized_copper_grate",
    "waxed_weathered_copper_bulb",
    "waxed_weathered_copper_grate",
    "weathered_copper_bulb",
    "weathered_copper_grate",
    "white_stained_glass",
    "yellow_poplar_leaves",
    "yellow_stained_glass",
];
const CONDUCTOR_ALWAYS: &[&str] = &["soul_sand", "mud"];
const CONDUCTOR_SHULKER: &[&str] = &[
    "black_shulker_box",
    "blue_shulker_box",
    "brown_shulker_box",
    "cyan_shulker_box",
    "gray_shulker_box",
    "green_shulker_box",
    "light_blue_shulker_box",
    "light_gray_shulker_box",
    "lime_shulker_box",
    "magenta_shulker_box",
    "orange_shulker_box",
    "pink_shulker_box",
    "purple_shulker_box",
    "red_shulker_box",
    "shulker_box",
    "white_shulker_box",
    "yellow_shulker_box",
];

#[derive(Clone, Copy)]
enum RedstoneConductor {
    Static(bool),
    ShulkerShape,
}

fn conductor_overrides(
    registry: &Registry,
) -> Result<BTreeMap<BlockId, RedstoneConductor>, OfficialError> {
    let mut result = BTreeMap::new();
    for (names, predicate) in [
        (CONDUCTOR_NEVER, RedstoneConductor::Static(false)),
        (CONDUCTOR_ALWAYS, RedstoneConductor::Static(true)),
        (CONDUCTOR_SHULKER, RedstoneConductor::ShulkerShape),
    ] {
        for name in names {
            let block = registry
                .id(name)
                .map(BlockId)
                .ok_or_else(|| invalid(format!("missing official conductor block {name}")))?;
            if result.insert(block, predicate).is_some() {
                return Err(invalid(format!(
                    "duplicate official conductor block {name}"
                )));
            }
        }
    }
    Ok(result)
}

#[derive(serde::Deserialize)]
struct ReportBlock {
    #[serde(default)]
    properties: BTreeMap<String, Vec<String>>,
    states: Vec<ReportState>,
}
#[derive(serde::Deserialize)]
struct ReportState {
    id: u32,
    #[serde(default)]
    default: bool,
    #[serde(default)]
    properties: Properties,
}

struct BlockEntry {
    default_state: BlockStateId,
    states: BTreeMap<Properties, BlockStateId>,
    preferred: Option<ToolKind>,
    required_tier: Option<ToolTier>,
}

struct StateEntry {
    block: BlockId,
    properties: Properties,
    hardness: f32,
    requires_correct_tool: bool,
    redstone_conductor: RedstoneConductor,
}

pub(super) struct Blocks {
    registry: Registry,
    xp_blocks: BTreeSet<BlockId>,
    slipperiness: Vec<f32>,
    blocks: Vec<BlockEntry>,
    states: Vec<StateEntry>,
}

impl Blocks {
    pub(super) fn load(
        bytes: &[u8],
        registry: Registry,
        tags: &BlockTags,
    ) -> Result<Self, OfficialError> {
        let xp_blocks = XP_BLOCK_NAMES
            .into_iter()
            .map(|name| {
                registry
                    .id(name)
                    .map(BlockId)
                    .ok_or_else(|| invalid(format!("missing official XP block {name}")))
            })
            .collect::<Result<BTreeSet<_>, _>>()?;
        if xp_blocks.len() != XP_BLOCK_NAMES.len() {
            return Err(invalid("duplicate official XP block ID"));
        }
        // Pinned 26.3 Blocks.class and Properties constructor (board #1180).
        let mut slipperiness = vec![0.6_f32; registry.len()];
        for (name, value) in [
            ("ice", 0.98_f32),
            ("packed_ice", 0.98),
            ("frosted_ice", 0.98),
            ("slime_block", 0.8),
            ("blue_ice", 0.989),
        ] {
            let id = registry
                .id(name)
                .ok_or_else(|| invalid(format!("missing official friction block {name}")))?;
            slipperiness[id as usize] = value;
        }
        let conductor_overrides = conductor_overrides(&registry)?;
        let mut report: BTreeMap<String, ReportBlock> = parse_json("blocks.json", bytes)?;
        if report.len() != registry.len() {
            return Err(invalid("block report/registry count mismatch"));
        }
        let state_count = report
            .values()
            .map(|block| block.states.len())
            .sum::<usize>();
        let mut all_states = BTreeMap::new();
        let mut blocks = Vec::with_capacity(registry.len());
        for (index, name) in registry.names().iter().enumerate() {
            let block_id = BlockId(index as u32);
            let reported = report
                .remove(name)
                .ok_or_else(|| invalid(format!("block report missing {name}")))?;
            let mut properties_seen = BTreeMap::new();
            let mut default = None;
            for state in reported.states {
                if state.properties.len() != reported.properties.len()
                    || state.properties.iter().any(|(key, value)| {
                        !reported
                            .properties
                            .get(key)
                            .is_some_and(|values| values.contains(value))
                    })
                {
                    return Err(invalid(format!(
                        "invalid properties in block {name} state {}",
                        state.id
                    )));
                }
                let id = BlockStateId(state.id);
                if state.default && default.replace(id).is_some() {
                    return Err(invalid(format!("multiple default states for {name}")));
                }
                let physics = official_block_physics_26_3(state.id).ok_or_else(|| {
                    invalid(format!("no official physics for state {}", state.id))
                })?;
                let redstone_conductor = match conductor_overrides.get(&block_id) {
                    Some(&predicate) => predicate,
                    None if physics.has_cached_support() => {
                        RedstoneConductor::Static(physics.full_collision_in_empty_context())
                    }
                    None => {
                        return Err(invalid(format!(
                            "unhandled world-dependent conductor state {}",
                            state.id
                        )));
                    }
                };
                if properties_seen
                    .insert(state.properties.clone(), id)
                    .is_some()
                    || all_states
                        .insert(
                            state.id,
                            StateEntry {
                                block: block_id,
                                properties: state.properties,
                                hardness: physics.hardness(),
                                requires_correct_tool: physics.requires_correct_tool(),
                                redstone_conductor,
                            },
                        )
                        .is_some()
                {
                    return Err(invalid(format!(
                        "duplicate block state ID/properties for {name}"
                    )));
                }
            }
            // Each reported property has its distinct set of supported values.
            if reported.properties.values().any(|values| {
                values.is_empty() || values.iter().collect::<BTreeSet<_>>().len() != values.len()
            }) {
                return Err(invalid(format!("invalid block property domain for {name}")));
            }
            let expected = reported
                .properties
                .values()
                .try_fold(1usize, |count, values| count.checked_mul(values.len()))
                .ok_or_else(|| invalid("block state property count overflow"))?;
            if properties_seen.len() != expected {
                return Err(invalid(format!(
                    "incomplete state property combinations for {name}"
                )));
            }
            let preferred = [
                ("mineable/pickaxe", ToolKind::Pickaxe),
                ("mineable/axe", ToolKind::Axe),
                ("mineable/shovel", ToolKind::Shovel),
                ("mineable/hoe", ToolKind::Hoe),
            ]
            .into_iter()
            .find_map(|(tag, kind)| tags.contains(tag, block_id.0).then_some(kind));
            let required_tier = if tags.contains("needs_diamond_tool", block_id.0) {
                Some(ToolTier::Diamond)
            } else if tags.contains("needs_iron_tool", block_id.0) {
                Some(ToolTier::Iron)
            } else if tags.contains("needs_stone_tool", block_id.0) {
                Some(ToolTier::Stone)
            } else {
                None
            };
            blocks.push(BlockEntry {
                default_state: default
                    .ok_or_else(|| invalid(format!("no default state for {name}")))?,
                states: properties_seen,
                preferred,
                required_tier,
            });
        }
        if all_states.len() != state_count || all_states.keys().copied().ne(0..state_count as u32) {
            return Err(invalid("non-dense or duplicate official block states"));
        }
        let states = all_states.into_values().collect();
        Ok(Self {
            registry,
            xp_blocks,
            slipperiness,
            blocks,
            states,
        })
    }

    pub(super) fn id(&self, name: &str) -> Option<BlockId> {
        self.registry.id(name).map(BlockId)
    }
    pub(super) fn name(&self, block: BlockId) -> Option<&str> {
        self.registry.name(block.0)
    }
    pub(super) fn drops_experience(&self, block: BlockId) -> bool {
        self.name(block).is_some() && self.xp_blocks.contains(&block)
    }
    pub(super) fn slipperiness(&self, block: BlockId) -> Option<f32> {
        self.slipperiness.get(block.0 as usize).copied()
    }
    pub(super) fn default_state(&self, block: BlockId) -> Option<BlockStateId> {
        Some(self.blocks.get(block.0 as usize)?.default_state)
    }
    pub(super) fn state_for(
        &self,
        block: BlockId,
        properties: &Properties,
    ) -> Option<BlockStateId> {
        self.blocks
            .get(block.0 as usize)?
            .states
            .get(properties)
            .copied()
    }
    pub(super) fn properties(&self, state: BlockStateId) -> Option<&Properties> {
        Some(&self.states.get(state.0 as usize)?.properties)
    }
    pub(super) fn block_id(&self, state: BlockStateId) -> Option<BlockId> {
        Some(self.states.get(state.0 as usize)?.block)
    }
    pub(super) fn hardness(&self, state: BlockStateId) -> Option<f32> {
        Some(self.states.get(state.0 as usize)?.hardness)
    }
    pub(super) fn correct_tool_required(&self, state: BlockStateId) -> Option<bool> {
        Some(self.states.get(state.0 as usize)?.requires_correct_tool)
    }
    pub(super) fn preferred(&self, state: BlockStateId) -> Option<ToolKind> {
        self.blocks.get(self.block_id(state)?.0 as usize)?.preferred
    }
    pub(super) fn required_tier(&self, state: BlockStateId) -> Option<ToolTier> {
        let entry = self.states.get(state.0 as usize)?;
        let block = self.blocks.get(entry.block.0 as usize)?;
        block.required_tier.or_else(|| {
            (entry.requires_correct_tool && block.preferred.is_some()).then_some(ToolTier::Wood)
        })
    }
    pub(super) fn registry(&self) -> &Registry {
        &self.registry
    }
    pub(super) fn block_count(&self) -> usize {
        self.blocks.len()
    }
    pub(super) fn state_count(&self) -> usize {
        self.states.len()
    }
}

impl super::OfficialData {
    /// Exact static predicate; shulker without a BE has vanilla's full-block
    /// fallback. R-570: N3 admits no chest opening under a shulker with unknown
    /// animation, matching the closed lid. None requests this fail-closed
    /// admission; actual animated collision shape authority belongs to N4.
    pub(crate) fn block_redstone_conductor(
        &self,
        state: BlockStateId,
        has_block_entity: bool,
    ) -> Option<bool> {
        match self.blocks.states.get(state.0 as usize)?.redstone_conductor {
            RedstoneConductor::Static(value) => Some(value),
            RedstoneConductor::ShulkerShape if !has_block_entity => Some(true),
            RedstoneConductor::ShulkerShape => None,
        }
    }
}

/// An immutable official transformation rule with resolved target state.
/// Conditions and additional effects remain explicit for the commit planner.
#[derive(Debug)]
pub struct BlockTransform {
    pub replacement: BlockStateId,
    pub requires_air_above: bool,
    pub disallow_down: bool,
    pub item_damage_per_use: u32,
    pub loot_id: Option<String>,
    pub drop_strategy: Option<String>,
    pub transform_type: Option<String>,
    pub update_from_neighbors: bool,
    pub sound: String,
    pub particle: Option<String>,
}

#[derive(serde::Deserialize)]
struct RawTransform {
    block_state_provider: TransformProvider,
    #[serde(default)]
    disallowed_faces: Vec<String>,
    item_damage_per_use: u32,
    loot: Option<String>,
    drop_strategy: Option<String>,
    transform_type: Option<String>,
    #[serde(default = "default_neighbor_update")]
    update_from_neighbors: bool,
    sound: String,
    particle: Option<String>,
}

fn default_neighbor_update() -> bool {
    true
}

#[derive(serde::Deserialize)]
struct TransformProvider {
    #[serde(rename = "type")]
    kind: String,
    rules: Vec<TransformRule>,
}

#[derive(serde::Deserialize)]
struct TransformRule {
    if_true: TransformPredicate,
    then: TransformOutput,
}

#[derive(serde::Deserialize)]
#[serde(tag = "type")]
enum TransformPredicate {
    #[serde(rename = "minecraft:matching_blocks")]
    MatchingBlocks {
        blocks: String,
        #[serde(default)]
        offset: [i32; 3],
    },
    #[serde(rename = "minecraft:matching_block_tag")]
    MatchingBlockTag {
        tag: String,
        #[serde(default)]
        offset: [i32; 3],
    },
    #[serde(rename = "minecraft:all_of")]
    AllOf { predicates: Vec<TransformPredicate> },
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum TransformOutput {
    Copy {
        #[serde(rename = "type")]
        kind: String,
        source: StateSpec,
    },
    Direct(StateSpec),
}

#[derive(serde::Deserialize)]
struct StateSpec {
    id: String,
    #[serde(default)]
    properties: Properties,
}

struct TransformCondition {
    blocks: BTreeSet<u32>,
    requires_air_above: bool,
}

impl TransformPredicate {
    fn compile(
        &self,
        blocks: &Registry,
        tags: &BlockTags,
    ) -> Result<TransformCondition, OfficialError> {
        match self {
            Self::MatchingBlocks {
                blocks: name,
                offset: [0, 0, 0],
            } => {
                let id = blocks
                    .id(name)
                    .ok_or_else(|| invalid(format!("unknown transformer block {name}")))?;
                Ok(TransformCondition {
                    blocks: BTreeSet::from([id]),
                    requires_air_above: false,
                })
            }
            Self::MatchingBlockTag {
                tag,
                offset: [0, 0, 0],
            } => {
                let ids = tags
                    .members(tag)
                    .ok_or_else(|| invalid(format!("unknown transformer block tag {tag}")))?;
                Ok(TransformCondition {
                    blocks: ids.clone(),
                    requires_air_above: false,
                })
            }
            Self::MatchingBlockTag {
                tag,
                offset: [0, 1, 0],
            } if tag == "minecraft:air" => Ok(TransformCondition {
                blocks: (0..blocks.len() as u32).collect(),
                requires_air_above: true,
            }),
            Self::AllOf { predicates } if !predicates.is_empty() => {
                let mut result = TransformCondition {
                    blocks: (0..blocks.len() as u32).collect(),
                    requires_air_above: false,
                };
                for predicate in predicates {
                    let part = predicate.compile(blocks, tags)?;
                    result.blocks.retain(|id| part.blocks.contains(id));
                    result.requires_air_above |= part.requires_air_above;
                }
                Ok(result)
            }
            _ => Err(invalid(
                "unsupported official transformer predicate or offset",
            )),
        }
    }
}

pub(super) struct Transforms {
    axe: BTreeMap<BlockStateId, BlockTransform>,
    hoe: BTreeMap<BlockStateId, BlockTransform>,
    shovel: BTreeMap<BlockStateId, BlockTransform>,
}

impl Transforms {
    pub(super) fn load(
        jar: &super::jar_reader::Jar<'_>,
        blocks: &Blocks,
        tags: &BlockTags,
    ) -> Result<Self, OfficialError> {
        Ok(Self {
            axe: Self::load_kind(jar, "axe", blocks, tags)?,
            hoe: Self::load_kind(jar, "hoe", blocks, tags)?,
            shovel: Self::load_kind(jar, "shovel", blocks, tags)?,
        })
    }

    fn load_kind(
        jar: &super::jar_reader::Jar<'_>,
        name: &str,
        blocks: &Blocks,
        tags: &BlockTags,
    ) -> Result<BTreeMap<BlockStateId, BlockTransform>, OfficialError> {
        let path = format!("data/minecraft/block_transformer/{name}.json");
        let groups: Vec<RawTransform> = parse_json(&path, &jar.read(&path, 4 * 1024 * 1024)?)?;
        let mut map = BTreeMap::new();
        for group in groups {
            if group.block_state_provider.kind != "minecraft:rule_based"
                || group.disallowed_faces.iter().any(|face| face != "down")
            {
                return Err(invalid(format!(
                    "unsupported official transform group: {name}"
                )));
            }
            for rule in &group.block_state_provider.rules {
                let condition = rule.if_true.compile(blocks.registry(), tags)?;
                let (target, copy) = match &rule.then {
                    TransformOutput::Copy { kind, source }
                        if kind == "minecraft:copy_properties" =>
                    {
                        (source, true)
                    }
                    TransformOutput::Direct(target) => (target, false),
                    TransformOutput::Copy { .. } => {
                        return Err(invalid("unknown transformer state provider"));
                    }
                };
                let target_id = blocks
                    .id(&target.id)
                    .ok_or_else(|| invalid(format!("unknown transform target {}", target.id)))?;
                let target_default = blocks
                    .default_state(target_id)
                    .ok_or_else(|| invalid("missing transform target default"))?;
                let mut target_properties = blocks
                    .properties(target_default)
                    .ok_or_else(|| invalid("missing target properties"))?
                    .clone();
                for (key, value) in &target.properties {
                    if !target_properties.contains_key(key) {
                        return Err(invalid(format!("unknown transform target property {key}")));
                    }
                    target_properties.insert(key.clone(), value.clone());
                }
                for source_id in condition.blocks {
                    let source = blocks
                        .blocks
                        .get(source_id as usize)
                        .ok_or_else(|| invalid("missing source transform block"))?;
                    for (source_properties, source_state) in &source.states {
                        let mut properties = target_properties.clone();
                        if copy {
                            for (key, value) in source_properties {
                                if properties.contains_key(key) {
                                    properties.insert(key.clone(), value.clone());
                                }
                            }
                        }
                        let replacement =
                            blocks.state_for(target_id, &properties).ok_or_else(|| {
                                invalid(format!("unsupported transform target state {}", target.id))
                            })?;
                        let transform = BlockTransform {
                            replacement,
                            requires_air_above: condition.requires_air_above,
                            disallow_down: !group.disallowed_faces.is_empty(),
                            item_damage_per_use: group.item_damage_per_use,
                            loot_id: group.loot.clone(),
                            drop_strategy: group.drop_strategy.clone(),
                            transform_type: group.transform_type.clone(),
                            update_from_neighbors: group.update_from_neighbors,
                            sound: group.sound.clone(),
                            particle: group.particle.clone(),
                        };
                        if map.insert(*source_state, transform).is_some() {
                            return Err(invalid(format!(
                                "overlapping official transformer state: {name}"
                            )));
                        }
                    }
                }
            }
        }
        if map.is_empty() {
            return Err(invalid(format!("empty official transformer: {name}")));
        }
        Ok(map)
    }
    pub(super) fn lookup(&self, kind: ToolKind, state: BlockStateId) -> Option<&BlockTransform> {
        match kind {
            ToolKind::Axe => self.axe.get(&state),
            ToolKind::Hoe => self.hoe.get(&state),
            ToolKind::Shovel => self.shovel.get(&state),
            _ => None,
        }
    }
}
