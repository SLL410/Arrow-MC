//! Startup compilation from the immutable official registry (R4/R5), and
//! bounded N2 effective mining facts from the current read-only state owners.
//! Unsupported loot programs remain explicitly unsupported, never no-drop success.

use std::collections::{BTreeMap, BTreeSet};

use arrow_game::{
    change::{Reject, RejectCode, ResyncHint},
    effects::ActiveEffect,
    item::{ComponentPatchEntry, InventoryRead, ItemStack, SlotIndex},
    mining::{
        HeldToolDamage, LootRead, MiningEnchantments, MiningHarvestInput, MiningLootCondition,
        MiningLootCount, MiningLootEntry, MiningLootPool, MiningLootTable, ResolvedTransform,
        TransformRead, correct_for_drops,
    },
    types::{
        BlockId, BlockPos, BlockRead, BlockStateId, EnchantId, GameMode, ItemId, ItemRead,
        MobEffectId, ToolKind,
    },
};
use serde_json::{Map, Value};
use thiserror::Error;

use super::ingress::{MiningDigFacts, MiningTransformFacts};
use crate::{
    official::{BlockTransform, OfficialData},
    state::{player::PlayerRecord, world::WorldState},
};

/// R332/D025/R366: verified, bounded MC 26.3 base player reach, not a
/// general dynamic attribute system. ABORT deliberately needs no block or
/// eye-medium observations; its current player is generation-fenced by the caller.
pub fn n2_mining_reach(player: &PlayerRecord) -> f64 {
    if player.mode() == GameMode::Creative {
        5.0
    } else {
        4.5
    }
}

fn invalid_facts(target: BlockPos, message: impl Into<String>) -> Reject {
    Reject::new(
        RejectCode::RuleViolation,
        message,
        Some(ResyncHint::Block(target)),
    )
}

fn reject_custom_modifiers(stack: &ItemStack, target: BlockPos) -> Result<(), Reject> {
    if stack.components.unknown_raw.keys().any(|name| {
        matches!(
            name.as_str(),
            "minecraft:attribute_modifiers"
                | "attribute_modifiers"
                | "!minecraft:attribute_modifiers"
                | "!attribute_modifiers"
        )
    }) {
        return Err(invalid_facts(
            target,
            "custom attribute modifiers outside N2 effective-facts scope",
        ));
    }
    Ok(())
}

fn effective_enchantment_level(
    stack: &ItemStack,
    empty_prototype: bool,
    enchantment: EnchantId,
) -> Result<u16, MiningDataError> {
    match &stack.components.enchantments {
        ComponentPatchEntry::Inherit if !empty_prototype => {
            Err(MiningDataError::UnsupportedEnchantmentPrototype)
        }
        _ => Ok(stack.enchant_level(enchantment)),
    }
}

fn default_enchantments_empty(components: &BTreeMap<String, Value>) -> bool {
    components
        .get("minecraft:enchantments")
        .is_none_or(|value| value.as_object().is_some_and(Map::is_empty))
}

/// Actual item owner and already loaded official metadata only. No file read,
/// runtime JSON decoding, or table recompilation. The general equipment
/// adapter remains the sole owner of harvest/tool/durability facts.
fn effective_facts_enchantment(
    official: &OfficialData,
    stack: &ItemStack,
    enchantment: EnchantId,
    target: BlockPos,
) -> Result<u16, Reject> {
    let components = official
        .item_components(stack.item)
        .ok_or_else(|| invalid_facts(target, "unknown effective-facts item"))?;
    effective_enchantment_level(stack, default_enchantments_empty(components), enchantment)
        .map_err(|error| invalid_facts(target, error.to_string()))
}

/// R332/D025: derive bounded N2 effective digging facts from the actual
/// admitted player and authoritative world. Caller fences its ConnGen before
/// lending the PlayerRecord. Adventure/spectator may not break under N2;
/// custom attribute patches and unavailable owner observations fail closed.
/// Standing eye height is read from PlayerRecord, not the client. The
/// existing MiningPlanningRead::dig_inputs applies the real active
/// Haste/Conduit/Fatigue effects once using the startup-resolved IDs and the
/// same current player's effects; do not fold those multipliers in twice.
pub fn derive_n2_mining_dig_facts(
    official: &OfficialData,
    world: &WorldState,
    player: &PlayerRecord,
    target: BlockPos,
) -> Result<MiningDigFacts, Reject> {
    let inventory = player.inventory();
    let state = world
        .block_state(target)
        .ok_or_else(|| invalid_facts(target, "unloaded mining target"))?;
    official
        .block_requires_correct_tool(state)
        .ok_or_else(|| invalid_facts(target, "unknown mining target state"))?;

    let efficiency_id = official
        .enchantment_by_name("minecraft:efficiency")
        .ok_or_else(|| invalid_facts(target, "official efficiency missing"))?;
    let aqua_id = official
        .enchantment_by_name("minecraft:aqua_affinity")
        .ok_or_else(|| invalid_facts(target, "official aqua_affinity missing"))?;
    let efficiency = if let Some(held) = inventory.held_item() {
        reject_custom_modifiers(held, target)?;
        f32::from(effective_facts_enchantment(
            official,
            held,
            efficiency_id,
            target,
        )?)
    } else {
        0.0
    };
    if let Some(offhand) = inventory.slot(SlotIndex(40)) {
        reject_custom_modifiers(offhand, target)?;
    }
    let mining_efficiency = if efficiency > 0.0 {
        efficiency * efficiency + 1.0
    } else {
        0.0
    };
    let mut aqua_affinity = false;
    for slot in 36..=39 {
        let Some(stack) = inventory.slot(SlotIndex(slot)) else {
            continue;
        };
        reject_custom_modifiers(stack, target)?;
        aqua_affinity |= effective_facts_enchantment(official, stack, aqua_id, target)? > 0;
    }

    let pos = player.position();
    let xyz = [pos.x.floor(), player.eye_y().floor(), pos.z.floor()];
    if xyz
        .iter()
        .any(|v| !v.is_finite() || !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(v))
    {
        return Err(invalid_facts(target, "invalid eye position"));
    }
    let eye = BlockPos::new(xyz[0] as i32, xyz[1] as i32, xyz[2] as i32);
    let state = world
        .block_state(eye)
        .ok_or_else(|| invalid_facts(target, "unloaded eye medium"))?;
    let block = official
        .block_id(state)
        .ok_or_else(|| invalid_facts(target, "unknown eye medium"))?;
    let water = official
        .block_by_name("minecraft:water")
        .ok_or_else(|| invalid_facts(target, "official water missing"))?;
    Ok(MiningDigFacts {
        target,
        reach: n2_mining_reach(player),
        may_break: matches!(player.mode(), GameMode::Survival | GameMode::Creative),
        mining_efficiency,
        block_break_speed: 1.0,
        submerged_mining_speed: if aqua_affinity { 1.0 } else { 0.2 },
        eyes_underwater: block == water,
    })
}

/// R366: same bounded transform admission as the existing N2 owner, without
/// borrowing dig-only target/medium/harvest facts. Packet hit and current
/// ConnGen validation remain with the caller; the actual transform planner
/// checks its block preimage and tool. Reject unsupported held attribute
/// modifiers, exactly as in the prior engine transform path.
pub fn derive_n2_mining_transform_facts(
    player: &PlayerRecord,
    target: BlockPos,
) -> Result<MiningTransformFacts, Reject> {
    if let Some(held) = player.inventory().held_item() {
        reject_custom_modifiers(held, target)?;
    }
    Ok(MiningTransformFacts {
        target,
        reach: n2_mining_reach(player),
        may_use: matches!(
            player.mode(),
            GameMode::Survival | GameMode::Creative | GameMode::Adventure
        ),
    })
}

#[derive(Debug, Error)]
pub enum MiningDataError {
    #[error("official registry exceeds typed ID range")]
    IdRange,
    #[error("official registry has no entry for {0:?}")]
    MissingBlock(BlockId),
    #[error("official state has no owner for {0:?}")]
    MissingState(BlockStateId),
    #[error("official item has no typed prototype for {0:?}")]
    MissingItem(ItemId),
    #[error("unsupported official TOOL component for {0:?}")]
    UnsupportedTool(ItemId),
    #[error("held item contains a runtime TOOL override not compiled for N2")]
    UnsupportedToolPatch,
    #[error("inherited nonempty enchantment prototype requires resolved dynamic registry data")]
    UnsupportedEnchantmentPrototype,
    #[error("required official mining enchantment {0} is unavailable")]
    MissingEnchantment(&'static str),
    #[error("dynamic mining enchantment IDs must be distinct")]
    DuplicateEnchantIds,
    #[error("official armor tag or held item {0:?} is unavailable")]
    MissingArmorFact(ItemId),
    #[error("XP-bearing block {0:?} is outside N2 mining scope")]
    ExperienceBlock(BlockId),
    #[error("missing required official mining effect {0}")]
    MissingEffect(&'static str),
}

/// Statistics are derived from the actual startup compilation, not hard-coded
/// fixture counts. Unsupported documents are deliberately not counted as drops.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MiningDataStats {
    pub simple_loot: usize,
    pub empty_loot: usize,
    pub unsupported_loot: usize,
    pub strip_states: usize,
    pub till_states: usize,
    pub flatten_states: usize,
    pub air_states: usize,
}

/// Immutable derived programs, separate from live engine state. All source
/// identifiers and JSON are resolved here, once, before gameplay starts.
pub struct MiningTables {
    loot: BTreeMap<BlockId, MiningLootTable>,
    equipment: BTreeMap<ItemId, ItemPrototype>,
    strips: BTreeMap<BlockStateId, ResolvedTransform>,
    tills: BTreeMap<BlockStateId, ResolvedTransform>,
    flattens: BTreeMap<BlockStateId, ResolvedTransform>,
    air: BTreeSet<BlockStateId>,
    stats: MiningDataStats,
    speed_effects: MiningEffectIds,
    enchantments: MiningEnchantIds,
}

impl MiningTables {
    pub fn compile(official: &OfficialData) -> Result<Self, MiningDataError> {
        let mut tables = Self {
            loot: BTreeMap::new(),
            equipment: BTreeMap::new(),
            strips: BTreeMap::new(),
            tills: BTreeMap::new(),
            flattens: BTreeMap::new(),
            air: BTreeSet::new(),
            stats: MiningDataStats::default(),
            speed_effects: MiningEffectIds::compile(official)?,
            enchantments: MiningEnchantIds::compile(official)?,
        };
        let block_count =
            u32::try_from(official.block_count()).map_err(|_| MiningDataError::IdRange)?;
        for raw in 0..block_count {
            let block = BlockId(raw);
            if official.block_name(block).is_none() {
                return Err(MiningDataError::MissingBlock(block));
            }
            let table = official
                .block_loot(block)
                .and_then(|raw| {
                    parse_loot(raw, official)
                        .or_else(|| parse_ordinary_container_loot(raw, official, block))
                })
                .unwrap_or(MiningLootTable::Unsupported);
            match &table {
                MiningLootTable::NoDrops => tables.stats.empty_loot += 1,
                MiningLootTable::SingleRollPools(_) => tables.stats.simple_loot += 1,
                MiningLootTable::Unsupported => tables.stats.unsupported_loot += 1,
            }
            tables.loot.insert(block, table);
        }

        let item_count =
            u32::try_from(official.item_count()).map_err(|_| MiningDataError::IdRange)?;
        for raw in 0..item_count {
            let item = ItemId(raw);
            let components = official
                .item_components(item)
                .ok_or(MiningDataError::MissingItem(item))?;
            let damage_per_block = components
                .get("minecraft:tool")
                .map(|tool| {
                    let obj = tool
                        .as_object()
                        .ok_or(MiningDataError::UnsupportedTool(item))?;
                    // D-009 / pinned Tool.class codec default, board #262.
                    match obj.get("damage_per_block") {
                        None => Ok(1),
                        Some(value) => value
                            .as_u64()
                            .and_then(|v| u32::try_from(v).ok())
                            .ok_or(MiningDataError::UnsupportedTool(item)),
                    }
                })
                .transpose()?;
            let default_enchantments_empty = default_enchantments_empty(components);
            tables.equipment.insert(
                item,
                ItemPrototype {
                    damage_per_block,
                    max_damage: official.max_damage(item),
                    damage_present: components.contains_key("minecraft:damage"),
                    unbreakable: components.contains_key("minecraft:unbreakable"),
                    default_enchantments_empty,
                },
            );
        }

        let state_count =
            u32::try_from(official.state_count()).map_err(|_| MiningDataError::IdRange)?;
        for raw in 0..state_count {
            let state = BlockStateId(raw);
            let block = official
                .block_id(state)
                .ok_or(MiningDataError::MissingState(state))?;
            if official.tag_contains("minecraft:air", block) {
                tables.air.insert(state);
            }
            compile_transform(official, state, ToolKind::Axe, &mut tables.strips);
            compile_transform(official, state, ToolKind::Hoe, &mut tables.tills);
            compile_transform(official, state, ToolKind::Shovel, &mut tables.flattens);
        }
        tables.stats.strip_states = tables.strips.len();
        tables.stats.till_states = tables.tills.len();
        tables.stats.flatten_states = tables.flattens.len();
        tables.stats.air_states = tables.air.len();
        Ok(tables)
    }

    pub fn stats(&self) -> MiningDataStats {
        self.stats
    }

    /// Borrow the shared official owner and derived tables, without creating a
    /// second registry or embedding self-referential engine fields.
    pub fn read<'a>(&'a self, official: &'a OfficialData) -> MiningData<'a> {
        MiningData {
            tables: self,
            official,
        }
    }
}

struct MiningEffectIds {
    haste: MobEffectId,
    conduit: MobEffectId,
    fatigue: MobEffectId,
}

impl MiningEffectIds {
    fn compile(official: &OfficialData) -> Result<Self, MiningDataError> {
        let effect = |name: &'static str| {
            official
                .effect_by_name(name)
                .ok_or(MiningDataError::MissingEffect(name))
        };
        Ok(Self {
            haste: effect("minecraft:haste")?,
            conduit: effect("minecraft:conduit_power")?,
            fatigue: effect("minecraft:mining_fatigue")?,
        })
    }
}

struct ItemPrototype {
    damage_per_block: Option<u32>,
    max_damage: Option<u32>,
    damage_present: bool,
    unbreakable: bool,
    default_enchantments_empty: bool,
}

/// Resolve once from the actual W8 wire-ordered dynamic registry (D-009,
/// R-283; seq195). No caller-supplied numbers or locally invented ordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MiningEnchantIds {
    efficiency: EnchantId,
    silk_touch: EnchantId,
    fortune: EnchantId,
    unbreaking: EnchantId,
}

impl MiningEnchantIds {
    fn compile(official: &OfficialData) -> Result<Self, MiningDataError> {
        let enchantment = |name: &'static str| {
            official
                .enchantment_by_name(name)
                .ok_or(MiningDataError::MissingEnchantment(name))
        };
        let efficiency = enchantment("minecraft:efficiency")?;
        let silk_touch = enchantment("minecraft:silk_touch")?;
        let fortune = enchantment("minecraft:fortune")?;
        let unbreaking = enchantment("minecraft:unbreaking")?;
        if BTreeSet::from([efficiency, silk_touch, fortune, unbreaking]).len() != 4 {
            return Err(MiningDataError::DuplicateEnchantIds);
        }
        Ok(Self {
            efficiency,
            silk_touch,
            fortune,
            unbreaking,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MiningEquipment {
    pub harvest: MiningHarvestInput,
    pub tool_speed: f32,
    pub correct_for_drops: bool,
    /// Resolved level for the actual owner attribute calculation; do not
    /// confuse this with a resolved effective mining_efficiency attribute.
    pub efficiency_level: u16,
}

pub struct MiningData<'a> {
    tables: &'a MiningTables,
    official: &'a OfficialData,
}

impl LootRead for MiningData<'_> {
    fn block_loot(&self, state: BlockStateId) -> Option<&MiningLootTable> {
        let block = self.official.block_id(state)?;
        self.tables.loot.get(&block)
    }

    fn max_stack_size(&self, item: ItemId) -> Option<u16> {
        ItemRead::max_stack_size(self.official, item)
    }
}

impl MiningData<'_> {
    pub(super) fn official(&self) -> &OfficialData {
        self.official
    }

    /// D-009 rejects XP-bearing breaks using the actual W8 OfficialData
    /// metadata (board560). Its bool getter is false for unknown IDs, so
    /// separately validate the block ID before interpreting the result.
    pub fn require_non_xp_break(&self, state: BlockStateId) -> Result<(), MiningDataError> {
        let block = self
            .official
            .block_id(state)
            .ok_or(MiningDataError::MissingState(state))?;
        if self.official.block_name(block).is_none() {
            return Err(MiningDataError::MissingBlock(block));
        }
        if self.official.block_drops_experience(block) {
            return Err(MiningDataError::ExperienceBlock(block));
        }
        Ok(())
    }

    /// Actual W8 official item-tag owner: unknown item/tag fails closed.
    pub fn held_item_is_armor(&self, item: ItemId) -> Result<bool, MiningDataError> {
        self.official
            .item_tag_contains("minecraft:enchantable/armor", item)
            .ok_or(MiningDataError::MissingArmorFact(item))
    }

    /// Resolve effective held components and actual W8 official armor tag.
    /// No caller boolean or inferred item suffix determines Unbreaking.
    /// Runtime TOOL programs are not silently treated as vanilla prototypes.
    /// Enchantment identities were resolved from actual W8 data at startup.
    pub fn equipment(
        &self,
        state: BlockStateId,
        held: Option<&ItemStack>,
    ) -> Result<MiningEquipment, MiningDataError> {
        let ids = self.tables.enchantments;
        let requires = self
            .official
            .block_requires_correct_tool(state)
            .ok_or(MiningDataError::MissingState(state))?;
        let Some(held) = held else {
            return Ok(MiningEquipment {
                harvest: MiningHarvestInput::default(),
                tool_speed: 1.0,
                correct_for_drops: correct_for_drops(requires, false),
                efficiency_level: 0,
            });
        };
        if held.components.unknown_raw.contains_key("minecraft:tool")
            || held.components.unknown_raw.contains_key("tool")
        {
            return Err(MiningDataError::UnsupportedToolPatch);
        }
        let defaults = self
            .tables
            .equipment
            .get(&held.item)
            .ok_or(MiningDataError::MissingItem(held.item))?;
        let held_item_is_armor = self.held_item_is_armor(held.item)?;
        // R241: a real TOOL component without W8's typed profile is not
        // an ordinary no-tool item; do not silently invent mining speed.
        if defaults.damage_per_block.is_some() && self.official.tool_info(held.item).is_none() {
            return Err(MiningDataError::UnsupportedTool(held.item));
        }
        let components = &held.components;
        let max_damage = match &components.max_damage {
            ComponentPatchEntry::Inherit => defaults.max_damage,
            ComponentPatchEntry::Add(value) => Some(*value),
            ComponentPatchEntry::Remove => None,
        };
        let damage_present = match &components.damage {
            ComponentPatchEntry::Inherit => defaults.damage_present,
            ComponentPatchEntry::Add(_) => true,
            ComponentPatchEntry::Remove => false,
        };
        // Match the merged ItemStack owner's present-component semantics:
        // an explicit Add is the unbreakable marker (including Add(false));
        // only Remove suppresses it. SDK false is projected as Remove.
        let unbreakable = match &components.unbreakable {
            ComponentPatchEntry::Inherit => defaults.unbreakable,
            ComponentPatchEntry::Add(_) => true,
            ComponentPatchEntry::Remove => false,
        };
        let level = |id| effective_enchantment_level(held, defaults.default_enchantments_empty, id);
        let damage = defaults
            .damage_per_block
            .map(|damage_per_block| HeldToolDamage {
                damage_per_block,
                max_damage: max_damage.filter(|_| damage_present).unwrap_or(0),
                unbreakable,
            });
        let tool_speed = self
            .official
            .tool_speed_for(held.item, state)
            .ok_or(MiningDataError::MissingItem(held.item))?;
        let tool_correct = self
            .official
            .tool_correct_for_drops(held.item, state)
            .ok_or(MiningDataError::MissingItem(held.item))?;
        Ok(MiningEquipment {
            harvest: MiningHarvestInput {
                damage,
                enchantments: MiningEnchantments {
                    silk_touch: level(ids.silk_touch)? != 0,
                    fortune: level(ids.fortune)?,
                    unbreaking: level(ids.unbreaking)?,
                },
                held_item_is_armor,
            },
            tool_speed,
            correct_for_drops: correct_for_drops(requires, tool_correct),
            efficiency_level: level(ids.efficiency)?,
        })
    }

    pub fn block_hardness(&self, state: BlockStateId) -> Result<f32, MiningDataError> {
        self.official
            .block_hardness(state)
            .ok_or(MiningDataError::MissingState(state))
    }

    /// Effective amplifiers of existing owner effects (Haste and Conduit
    /// Power share the stronger dig-speed amplifier).
    pub fn speed_effects(&self, effects: &[ActiveEffect]) -> (Option<u8>, Option<u8>) {
        let ids = &self.tables.speed_effects;
        let active = effects.iter().filter(|effect| effect.remaining_ticks > 0);
        let haste = active
            .clone()
            .filter(|effect| effect.effect == ids.haste || effect.effect == ids.conduit)
            .map(|effect| effect.amplifier)
            .max();
        let fatigue = active
            .filter(|effect| effect.effect == ids.fatigue)
            .map(|effect| effect.amplifier)
            .max();
        (haste, fatigue)
    }

    pub fn is_air(&self, state: BlockStateId) -> bool {
        self.tables.air.contains(&state)
    }

    pub fn resolved_transform(
        &self,
        tool: ItemId,
        original: BlockStateId,
    ) -> Option<ResolvedTransform> {
        let kind = self.official.tool_info(tool)?.kind;
        let source = match kind {
            ToolKind::Axe => &self.tables.strips,
            ToolKind::Hoe => &self.tables.tills,
            ToolKind::Shovel => &self.tables.flattens,
            ToolKind::Hand | ToolKind::Pickaxe | ToolKind::Sword | ToolKind::Shears => return None,
        };
        let entry = source.get(&original)?;
        Some(ResolvedTransform {
            kind: entry.kind,
            replacement: entry.replacement,
            requires_air_above: entry.requires_air_above,
            damage_per_use: entry.damage_per_use,
        })
    }
}

impl TransformRead for MiningData<'_> {
    fn transform(&self, tool: ItemId, original: BlockStateId) -> Option<ResolvedTransform> {
        self.resolved_transform(tool, original)
    }

    fn is_air(&self, state: BlockStateId) -> bool {
        self.tables.air.contains(&state)
    }
}

fn compile_transform(
    official: &OfficialData,
    state: BlockStateId,
    kind: ToolKind,
    out: &mut BTreeMap<BlockStateId, ResolvedTransform>,
) {
    let Some(source) = official.block_transform(kind, state) else {
        return;
    };
    if !standalone_transform(kind, source) {
        return;
    }
    out.insert(
        state,
        ResolvedTransform {
            kind,
            replacement: source.replacement,
            requires_air_above: source.requires_air_above,
            damage_per_use: source.item_damage_per_use,
        },
    );
}

fn standalone_transform(kind: ToolKind, source: &BlockTransform) -> bool {
    // Match the official data's actual group discriminator and semantic
    // flags; no block IDs or target state IDs are fabricated.
    let (sound, air, down) = match kind {
        ToolKind::Axe => ("minecraft:item.axe.strip", false, false),
        ToolKind::Hoe => ("minecraft:item.hoe.till", true, true),
        ToolKind::Shovel => ("minecraft:item.shovel.flatten", true, true),
        ToolKind::Hand | ToolKind::Pickaxe | ToolKind::Sword | ToolKind::Shears => return false,
    };
    source.sound == sound
        && source.requires_air_above == air
        && source.disallow_down == down
        && source.loot_id.is_none()
        && source.drop_strategy.is_none()
        && source.transform_type.is_none()
        && source.particle.is_none()
        && source.update_from_neighbors
        && source.item_damage_per_use > 0
}

fn only_keys(object: &Map<String, Value>, allowed: &[&str]) -> bool {
    object.keys().all(|key| allowed.contains(&key.as_str()))
}

/// A structurally absent loot table (at the registry boundary) is unsupported.
/// An explicit official minecraft:block document with zero pools is NoDrops.
fn parse_loot(raw: &Value, official: &OfficialData) -> Option<MiningLootTable> {
    let obj = raw.as_object()?;
    if obj.get("type")?.as_str()? != "minecraft:block"
        || !only_keys(obj, &["type", "random_sequence", "pools"])
        || obj
            .get("random_sequence")
            .is_some_and(|v| v.as_str().is_none())
    {
        return None;
    }
    let Some(pools) = obj.get("pools") else {
        return Some(MiningLootTable::NoDrops);
    };
    let pools = pools.as_array()?;
    if pools.is_empty() {
        return Some(MiningLootTable::NoDrops);
    }
    let programs = pools
        .iter()
        .map(|pool| parse_pool(pool, official))
        .collect::<Option<Vec<_>>>()?;
    Some(MiningLootTable::SingleRollPools(programs))
}

/// The four supported ordinary containers copy only custom_name in their
/// pinned loot table. Their break ingress rejects BE custom-name/latent-loot
/// fields, so the exact supported normal-mining projection is a single item.
/// Validate the complete startup document; no generic silent modifier skip.
fn parse_ordinary_container_loot(
    raw: &Value,
    official: &OfficialData,
    block: BlockId,
) -> Option<MiningLootTable> {
    let name = official.block_name(block)?;
    if !matches!(
        name,
        "minecraft:chest"
            | "minecraft:trapped_chest"
            | "minecraft:barrel"
            | "minecraft:dispenser"
            | "minecraft:dropper"
            | "minecraft:furnace"
            | "minecraft:blast_furnace"
            | "minecraft:smoker"
            | "minecraft:hopper"
    ) {
        return None;
    }
    let expected = serde_json::json!({
        "type": "minecraft:block",
        "pools": [{
            "condition": {"type": "minecraft:survives_explosion"},
            "entries": [{
                "type": "minecraft:item",
                "modifier": {"type": "minecraft:copy_components", "include": ["minecraft:custom_name"], "source": "block_entity"},
                "name": name,
            }],
            "rolls": 1,
        }],
        "random_sequence": format!("minecraft:blocks/{}", name.strip_prefix("minecraft:")?),
    });
    if raw != &expected {
        return None;
    }
    Some(MiningLootTable::SingleRollPools(vec![MiningLootPool {
        condition: MiningLootCondition::Always,
        entry: MiningLootEntry::Item {
            item: official.item_by_name(name)?,
            condition: MiningLootCondition::Always,
            count: MiningLootCount::Fixed(1),
        },
    }]))
}

fn parse_pool(raw: &Value, official: &OfficialData) -> Option<MiningLootPool> {
    let pool = raw.as_object()?;
    if !only_keys(pool, &["rolls", "entries", "condition"]) || pool.get("rolls")?.as_u64()? != 1 {
        return None;
    }
    // Multiple weighted entries would require a different typed program.
    let [entry] = pool.get("entries")?.as_array()?.as_slice() else {
        return None;
    };
    Some(MiningLootPool {
        condition: parse_condition(pool.get("condition"))?,
        entry: parse_entry(entry, official, 0)?,
    })
}

fn parse_condition(raw: Option<&Value>) -> Option<MiningLootCondition> {
    let Some(raw) = raw else {
        return Some(MiningLootCondition::Always);
    };
    if raw.as_str() == Some("minecraft:tool/can_silk_touch") {
        return Some(MiningLootCondition::SilkTouch);
    }
    let obj = raw.as_object()?;
    match obj.get("type")?.as_str()? {
        // This is the normal non-explosion mining context only.
        "minecraft:survives_explosion" if only_keys(obj, &["type"]) => {
            Some(MiningLootCondition::Always)
        }
        "minecraft:table_bonus"
            if only_keys(obj, &["type", "enchantment", "chances"])
                && obj.get("enchantment")?.as_str()? == "minecraft:fortune" =>
        {
            let chances = obj.get("chances")?.as_array()?;
            if chances.is_empty() {
                return None;
            }
            let values = chances
                .iter()
                .map(|chance| {
                    let value = chance.as_f64()?;
                    (value.is_finite() && (0.0..=1.0).contains(&value)).then_some(value as f32)
                })
                .collect::<Option<Vec<_>>>()?;
            Some(MiningLootCondition::FortuneChance(values))
        }
        _ => None,
    }
}

fn parse_entry(raw: &Value, official: &OfficialData, depth: usize) -> Option<MiningLootEntry> {
    // Bound recursion even if a malformed input slipped through official JSON.
    if depth >= 32 {
        return None;
    }
    let obj = raw.as_object()?;
    let condition = parse_condition(obj.get("condition"))?;
    match obj.get("type")?.as_str()? {
        "minecraft:item" if only_keys(obj, &["type", "name", "condition", "modifier"]) => {
            let item = official.item_by_name(obj.get("name")?.as_str()?)?;
            let count = parse_count(obj.get("modifier"))?;
            Some(MiningLootEntry::Item {
                item,
                condition,
                count,
            })
        }
        "minecraft:alternatives" if only_keys(obj, &["type", "children", "condition"]) => {
            let children = obj.get("children")?.as_array()?;
            if children.is_empty() {
                return None;
            }
            let children = children
                .iter()
                .map(|child| parse_entry(child, official, depth + 1))
                .collect::<Option<Vec<_>>>()?;
            Some(MiningLootEntry::Alternatives {
                condition,
                children,
            })
        }
        "minecraft:empty" if only_keys(obj, &["type", "condition"]) => {
            Some(MiningLootEntry::Empty { condition })
        }
        _ => None,
    }
}

fn parse_count(raw: Option<&Value>) -> Option<MiningLootCount> {
    let Some(raw) = raw else {
        return Some(MiningLootCount::Fixed(1));
    };
    let modifiers = raw
        .as_array()
        .map_or_else(|| std::slice::from_ref(raw), Vec::as_slice);
    let mut count = 1_u16;
    let mut set = false;
    let mut fortune = false;
    for modifier in modifiers {
        let obj = modifier.as_object()?;
        match obj.get("type")?.as_str()? {
            "minecraft:explosion_decay" if only_keys(obj, &["type"]) => {}
            "minecraft:set_count"
                if !set
                    && !fortune
                    && only_keys(obj, &["type", "count", "add"])
                    && obj.get("add").is_none_or(|v| v.as_bool() == Some(false)) =>
            {
                count = u16::try_from(obj.get("count")?.as_u64()?).ok()?;
                if count == 0 {
                    return None;
                }
                set = true;
            }
            "minecraft:apply_bonus"
                if !fortune
                    && only_keys(obj, &["type", "enchantment", "formula"])
                    && obj.get("enchantment")?.as_str()? == "minecraft:fortune"
                    && obj.get("formula")?.as_str()? == "minecraft:ore_drops" =>
            {
                fortune = true;
            }
            _ => return None,
        }
    }
    Some(if fortune {
        MiningLootCount::OreFortune(count)
    } else {
        MiningLootCount::Fixed(count)
    })
}
