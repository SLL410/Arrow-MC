use crate::types::GameMode;

/// Values resolved from the actual held item's effective TOOL and durability
/// components. An absent tool component is represented by None, not guessed
/// from an item ID or the name of a tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeldToolDamage {
    pub damage_per_block: u32,
    pub max_damage: u32,
    pub unbreakable: bool,
}

/// A requested durability cost, to be applied via the common commit path.
/// The item owner resolves durability enchantments before committing the cost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DurabilityCost {
    pub delta: u32,
    pub max_damage: u32,
}

/// Block.requiresCorrectToolForDrops and the effective item tool rule are
/// independent: tools can break a block even if it will yield no loot.
pub fn correct_for_drops(requires_correct_tool: bool, tool_correct: bool) -> bool {
    !requires_correct_tool || tool_correct
}

pub fn should_drop(mode: GameMode, correct_for_drops: bool) -> bool {
    matches!(mode, GameMode::Survival | GameMode::Adventure) && correct_for_drops
}

/// The official Item.mineBlock rule charges TOOL.damagePerBlock only for
/// non-zero hardness. A wrong tool may still take damage even if no loot drops.
pub fn mining_durability_cost(
    mode: GameMode,
    hardness: f32,
    tool: Option<HeldToolDamage>,
) -> Option<DurabilityCost> {
    if !matches!(mode, GameMode::Survival | GameMode::Adventure)
        || !hardness.is_finite()
        || hardness <= 0.0
    {
        return None;
    }
    let tool = tool?;
    if tool.unbreakable || tool.max_damage == 0 || tool.damage_per_block == 0 {
        return None;
    }
    Some(DurabilityCost {
        delta: tool.damage_per_block,
        max_damage: tool.max_damage,
    })
}

use crate::item::ItemStack;
use crate::types::{BlockStateId, DeterministicRng, ItemId};

/// Typed, normal-player-mining loot data compiled once by official/. Unknown
/// loot constructs must be marked Unsupported, never translated to NoDrops.
#[derive(Clone, Debug, PartialEq)]
pub enum MiningLootTable {
    NoDrops,
    Unsupported,
    SingleRollPools(Vec<MiningLootPool>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct MiningLootPool {
    pub condition: MiningLootCondition,
    pub entry: MiningLootEntry,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MiningLootEntry {
    Item {
        item: ItemId,
        condition: MiningLootCondition,
        count: MiningLootCount,
    },
    Alternatives {
        condition: MiningLootCondition,
        children: Vec<MiningLootEntry>,
    },
    Empty {
        condition: MiningLootCondition,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum MiningLootCondition {
    Always,
    SilkTouch,
    FortuneChance(Vec<f32>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MiningLootCount {
    Fixed(u16),
    OreFortune(u16),
}

/// Immutable lookup only. The engine adapter resolves official names and IDs
/// at load time rather than having a game rule reopen resources or parse names.
pub trait LootRead {
    fn block_loot(&self, state: BlockStateId) -> Option<&MiningLootTable>;
    fn max_stack_size(&self, item: ItemId) -> Option<u16>;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MiningEnchantments {
    pub silk_touch: bool,
    pub fortune: u16,
    pub unbreaking: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MiningLootError {
    MissingData,
    UnsupportedTable,
    InvalidRule,
    UnknownItem,
    InvalidEnchantment,
}

/// Official 26.3 unbreaking.json removes individual damage points with a
/// level-dependent chance. Armor and non-armor use distinct fractions.
pub fn apply_unbreaking(
    cost: DurabilityCost,
    level: u16,
    armor: bool,
    rng: &mut DeterministicRng,
) -> Option<DurabilityCost> {
    if level == 0 {
        return Some(cost);
    }
    let level = f32::from(level);
    let chance = if armor {
        (2.0 * level) / (5.0 * (level + 1.0))
    } else {
        level / (level + 1.0)
    };
    let delta = (0..cost.delta).filter(|_| rng.next_f32() >= chance).count() as u32;
    (delta != 0).then_some(DurabilityCost { delta, ..cost })
}

fn condition_matches(
    condition: &MiningLootCondition,
    enchantments: MiningEnchantments,
    rng: &mut DeterministicRng,
) -> Result<bool, MiningLootError> {
    match condition {
        MiningLootCondition::Always => Ok(true),
        MiningLootCondition::SilkTouch => Ok(enchantments.silk_touch),
        MiningLootCondition::FortuneChance(chances) => {
            if chances.is_empty()
                || chances
                    .iter()
                    .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
            {
                return Err(MiningLootError::InvalidRule);
            }
            let index = usize::from(enchantments.fortune).min(chances.len() - 1);
            Ok(rng.next_f32() < chances[index])
        }
    }
}

enum LootSelection {
    Skipped,
    Selected(Option<(ItemId, u32)>),
}

fn evaluate_entry(
    entry: &MiningLootEntry,
    enchantments: MiningEnchantments,
    rng: &mut DeterministicRng,
) -> Result<LootSelection, MiningLootError> {
    match entry {
        MiningLootEntry::Item {
            item,
            condition,
            count,
        } => {
            if !condition_matches(condition, enchantments, rng)? {
                return Ok(LootSelection::Skipped);
            }
            let amount = match count {
                MiningLootCount::Fixed(base) => u32::from(*base),
                MiningLootCount::OreFortune(base) => {
                    let level = u32::from(enchantments.fortune);
                    let bonus = if level == 0 {
                        0
                    } else {
                        rng.gen_range_u32(level + 2).saturating_sub(1)
                    };
                    u32::from(*base)
                        .checked_mul(bonus + 1)
                        .ok_or(MiningLootError::InvalidRule)?
                }
            };
            Ok(LootSelection::Selected(Some((*item, amount))))
        }
        MiningLootEntry::Alternatives {
            condition,
            children,
        } => {
            if !condition_matches(condition, enchantments, rng)? {
                return Ok(LootSelection::Skipped);
            }
            for child in children {
                let selection = evaluate_entry(child, enchantments, rng)?;
                if let LootSelection::Selected(_) = selection {
                    return Ok(selection);
                }
            }
            Ok(LootSelection::Skipped)
        }
        MiningLootEntry::Empty { condition } => {
            Ok(if condition_matches(condition, enchantments, rng)? {
                LootSelection::Selected(None)
            } else {
                LootSelection::Skipped
            })
        }
    }
}

/// Supports the typed one-roll player-mining subset used by the N2 showcase
/// (including actual stone/cobblestone alternatives, silk touch, ore fortune
/// and gravel's chance table). Unsupported official tables fail closed before
/// a transaction is constructed instead of yielding a guessed block item.
pub fn evaluate_mining_loot(
    read: &(impl LootRead + ?Sized),
    state: BlockStateId,
    enchantments: MiningEnchantments,
    rng: &mut DeterministicRng,
) -> Result<Vec<ItemStack>, MiningLootError> {
    if enchantments.fortune > 255 || enchantments.unbreaking > 255 {
        return Err(MiningLootError::InvalidEnchantment);
    }
    match read.block_loot(state).ok_or(MiningLootError::MissingData)? {
        MiningLootTable::NoDrops => Ok(Vec::new()),
        MiningLootTable::Unsupported => Err(MiningLootError::UnsupportedTable),
        MiningLootTable::SingleRollPools(pools) => {
            let mut stacks = Vec::new();
            for pool in pools {
                if !condition_matches(&pool.condition, enchantments, rng)? {
                    continue;
                }
                let LootSelection::Selected(Some((item, mut amount))) =
                    evaluate_entry(&pool.entry, enchantments, rng)?
                else {
                    continue;
                };
                let max_stack = read
                    .max_stack_size(item)
                    .filter(|count| *count != 0)
                    .ok_or(MiningLootError::UnknownItem)?;
                while amount != 0 {
                    let count = amount.min(u32::from(max_stack)) as u16;
                    stacks.push(ItemStack::new(item, count));
                    amount -= u32::from(count);
                }
            }
            Ok(stacks)
        }
    }
}
