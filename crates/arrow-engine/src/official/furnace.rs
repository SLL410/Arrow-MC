//! Pinned 26.3 furnace facts, resolved once at startup from JAR and item defaults.
use std::collections::{BTreeMap, BTreeSet};

use arrow_game::{container::FurnaceKind, types::ItemId};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;

use super::{
    OfficialData, OfficialError, blocks::Blocks, invalid, items::Items, jar_reader::Jar,
    parse_json, tags::ItemTags,
};

/// One exact smelting recipe. Inputs are resolved, unique, and ordered by ItemId.
#[derive(Debug)]
pub struct OfficialSmeltingRecipe {
    pub recipe_id: String,
    pub inputs: Vec<ItemId>,
    pub result: ItemId,
    pub result_count: u16,
    pub cooking_ticks: u32,
    pub experience: f32,
}

/// Pinned default item component facts, not custom stack component overrides.
#[derive(Debug)]
pub struct OfficialCookingFuel {
    pub burn_ticks_normal: u32,
    pub burn_ticks_fast: u32,
    pub speed_multiplier_normal: f32,
    pub speed_multiplier_fast: f32,
    pub crafting_remainder: Option<ItemId>,
}

pub(super) struct FurnaceData {
    recipes: [Vec<OfficialSmeltingRecipe>; 3],
    by_input: [BTreeMap<ItemId, usize>; 3],
    fuels: BTreeMap<ItemId, OfficialCookingFuel>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Ingredient {
    Single(String),
    Alternatives(Vec<String>),
}

#[derive(Deserialize)]
struct Smelting {
    ingredient: Ingredient,
    result: RecipeResult,
    cookingtime: u32,
    experience: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeResult {
    id: String,
    #[serde(default = "one")]
    count: u16,
}

const fn one() -> u16 {
    1
}

impl Ingredient {
    fn resolve(self, items: &Items, tags: &ItemTags) -> Result<Vec<ItemId>, OfficialError> {
        let alternatives = match self {
            Self::Single(name) => vec![name],
            Self::Alternatives(names) => names,
        };
        let mut resolved = BTreeSet::new();
        for name in alternatives {
            if name.starts_with('#') {
                // ItemTags already resolved the pinned recursive tag graph and
                // validated it against the official captured wire membership.
                for id in 0..items.len() as u32 {
                    if tags
                        .contains(&name, id)
                        .ok_or_else(|| invalid(format!("unknown smelting tag {name}")))?
                    {
                        resolved.insert(ItemId(id));
                    }
                }
            } else {
                resolved.insert(
                    items
                        .id(&name)
                        .ok_or_else(|| invalid(format!("unknown smelting input {name}")))?,
                );
            }
        }
        if resolved.is_empty() {
            return Err(invalid("empty smelting ingredient"));
        }
        Ok(resolved.into_iter().collect())
    }
}

fn load_recipes(
    jar: &Jar<'_>,
    items: &Items,
    tags: &ItemTags,
) -> Result<[Vec<OfficialSmeltingRecipe>; 3], OfficialError> {
    let mut recipes: [Vec<_>; 3] = std::array::from_fn(|_| Vec::new());
    for path in jar.names() {
        let Some(name) = path
            .strip_prefix("data/minecraft/recipe/")
            .and_then(|p| p.strip_suffix(".json"))
        else {
            continue;
        };
        let value: Value = parse_json(path, &jar.read(path, 1024 * 1024)?)?;
        let kind = match value
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid(format!("missing recipe type: {path}")))?
        {
            "minecraft:smelting" => FurnaceKind::Furnace,
            "minecraft:blasting" => FurnaceKind::BlastFurnace,
            "minecraft:smoking" => FurnaceKind::Smoker,
            _ => continue,
        };
        let raw: Smelting = serde_json::from_value(value)
            .map_err(|e| invalid(format!("invalid smelting recipe {path}: {e}")))?;
        let result = items
            .id(&raw.result.id)
            .ok_or_else(|| invalid(format!("unknown smelting result {path}")))?;
        if raw.cookingtime == 0
            || !raw.experience.is_finite()
            || raw.experience < 0.0
            || raw.result.count == 0
            || items
                .max_stack(result)
                .is_none_or(|max| raw.result.count > max)
        {
            return Err(invalid(format!(
                "invalid smelting time/experience/output count {path}"
            )));
        }
        recipes[kind.index()].push(OfficialSmeltingRecipe {
            recipe_id: format!("minecraft:{name}"),
            inputs: raw.ingredient.resolve(items, tags)?,
            result,
            result_count: raw.result.count,
            cooking_ticks: raw.cookingtime,
            experience: raw.experience,
        });
    }
    // Pinned 26.3: 73 smelting, 25 blasting, 9 smoking. The raw recipe
    // duration is 200 in all three; speed is a separate fuel provider.
    if recipes.each_ref().map(Vec::len) != [73, 25, 9] {
        return Err(invalid("official cooking recipe family count mismatch"));
    }
    Ok(recipes)
}

const FAST_COOKING: &str = "minecraft:block/fast_cooking";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FastPredicate {
    #[serde(rename = "type")]
    kind: String,
    blocks: BTreeSet<String>,
}

fn validate_fast_predicate(jar: &Jar<'_>, blocks: &Blocks) -> Result<(), OfficialError> {
    let path = "data/minecraft/predicate/block/fast_cooking.json";
    let predicate: FastPredicate = parse_json(path, &jar.read(path, 1024 * 1024)?)?;
    if predicate.kind != "minecraft:match_block"
        || predicate
            .blocks
            .iter()
            .map(String::as_str)
            .ne(["minecraft:blast_furnace", "minecraft:smoker"])
        || predicate
            .blocks
            .iter()
            .any(|name| blocks.id(name).is_none())
    {
        return Err(invalid("unsupported fast cooking block predicate"));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Conditional {
    #[serde(rename = "type")]
    kind: String,
    condition: String,
    on_false: String,
    on_true: String,
}

impl Conditional {
    fn branches<T: Copy>(&self, constants: &BTreeMap<String, T>) -> Result<[T; 2], OfficialError> {
        if self.kind != "minecraft:conditional" || self.condition != FAST_COOKING {
            return Err(invalid("unsupported cooking provider condition"));
        }
        let resolve = |name: &str| {
            constants
                .get(name)
                .copied()
                .ok_or_else(|| invalid(format!("unresolved cooking provider {name}")))
        };
        Ok([resolve(&self.on_false)?, resolve(&self.on_true)?])
    }
}

// The pinned provider graph contains only constants, this integer quotient,
// and the single context predicate above. Unsupported forms fail startup.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Division {
    #[serde(rename = "type")]
    kind: String,
    left: u32,
    right: Conditional,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum IntProvider {
    Constant(u32),
    Divide(Division),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FloatProvider {
    Constant(f32),
    Conditional(Conditional),
}

fn read_providers<T: DeserializeOwned>(
    jar: &Jar<'_>,
    prefix: &str,
) -> Result<BTreeMap<String, T>, OfficialError> {
    let mut values = BTreeMap::new();
    for path in jar.names() {
        let Some(name) = path
            .strip_prefix(prefix)
            .and_then(|p| p.strip_suffix(".json"))
        else {
            continue;
        };
        let value = parse_json(path, &jar.read(path, 1024 * 1024)?)?;
        values.insert(format!("minecraft:cooking/{name}"), value);
    }
    Ok(values)
}

fn load_burn_times(jar: &Jar<'_>) -> Result<BTreeMap<String, [u32; 2]>, OfficialError> {
    let providers: BTreeMap<_, IntProvider> =
        read_providers(jar, "data/minecraft/context_int_provider/cooking/")?;
    let constants: BTreeMap<_, _> = providers
        .iter()
        .filter_map(|(name, value)| match value {
            IntProvider::Constant(value) => Some((name.clone(), *value)),
            IntProvider::Divide(_) => None,
        })
        .collect();
    if providers.len() != 20 || constants.len() != 2 || constants.values().any(|v| *v == 0) {
        return Err(invalid("invalid cooking integer provider count/constants"));
    }
    providers
        .into_iter()
        .filter_map(|(name, value)| match value {
            IntProvider::Constant(_) => None,
            IntProvider::Divide(value) => Some((name, value)),
        })
        .map(|(name, value)| {
            if value.kind != "minecraft:div" {
                return Err(invalid(format!("unsupported cooking int provider {name}")));
            }
            let [normal_divisor, fast_divisor] = value.right.branches(&constants)?;
            // Both operands are positive; u32 division matches Java idiv truncation.
            let normal = value.left / normal_divisor;
            let fast = value.left / fast_divisor;
            if normal == 0 || fast == 0 {
                return Err(invalid(format!("zero cooking duration {name}")));
            }
            Ok((name, [normal, fast]))
        })
        .collect()
}

fn load_speeds(jar: &Jar<'_>) -> Result<BTreeMap<String, [f32; 2]>, OfficialError> {
    let providers: BTreeMap<_, FloatProvider> =
        read_providers(jar, "data/minecraft/context_float_provider/cooking/")?;
    let constants: BTreeMap<_, _> = providers
        .iter()
        .filter_map(|(name, value)| match value {
            FloatProvider::Constant(value) => Some((name.clone(), *value)),
            FloatProvider::Conditional(_) => None,
        })
        .collect();
    if providers.len() != 3
        || constants.len() != 2
        || constants.values().any(|v| !v.is_finite() || *v <= 0.0)
    {
        return Err(invalid("invalid cooking float provider count/constants"));
    }
    providers
        .into_iter()
        .filter_map(|(name, value)| match value {
            FloatProvider::Constant(_) => None,
            FloatProvider::Conditional(value) => Some((name, value)),
        })
        .map(|(name, value)| Ok((name, value.branches(&constants)?)))
        .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CookingFuelComponent {
    burn_time: String,
    speed_multiplier: String,
}

fn load_fuels(
    jar: &Jar<'_>,
    items: &Items,
    blocks: &Blocks,
) -> Result<BTreeMap<ItemId, OfficialCookingFuel>, OfficialError> {
    validate_fast_predicate(jar, blocks)?;
    let burn_times = load_burn_times(jar)?;
    let speeds = load_speeds(jar)?;
    let lava_bucket = items
        .id("minecraft:lava_bucket")
        .ok_or_else(|| invalid("missing lava_bucket"))?;
    let bucket = items
        .id("minecraft:bucket")
        .ok_or_else(|| invalid("missing bucket"))?;
    let mut fuels = BTreeMap::new();
    for id in 0..items.len() as u32 {
        let item = ItemId(id);
        let components = items
            .components(item)
            .ok_or_else(|| invalid("missing pinned item components"))?;
        let Some(value) = components.get("minecraft:cooking_fuel") else {
            continue;
        };
        let component: CookingFuelComponent = serde_json::from_value(value.clone())
            .map_err(|e| invalid(format!("invalid cooking fuel component for {item:?}: {e}")))?;
        let &[normal, fast] = burn_times.get(&component.burn_time).ok_or_else(|| {
            invalid(format!(
                "unknown fuel burn provider {}",
                component.burn_time
            ))
        })?;
        let &[normal_speed, fast_speed] =
            speeds.get(&component.speed_multiplier).ok_or_else(|| {
                invalid(format!(
                    "unknown fuel speed provider {}",
                    component.speed_multiplier
                ))
            })?;
        // Items.<clinit> has exactly five craftRemainder registrations; of them,
        // only lava_bucket has a default cooking_fuel component (board #1180/1183).
        fuels.insert(
            item,
            OfficialCookingFuel {
                burn_ticks_normal: normal,
                burn_ticks_fast: fast,
                speed_multiplier_normal: normal_speed,
                speed_multiplier_fast: fast_speed,
                crafting_remainder: (item == lava_bucket).then_some(bucket),
            },
        );
    }
    if fuels.len() != 347 || !fuels.contains_key(&lava_bucket) {
        return Err(invalid("official cooking fuel count/lava bucket mismatch"));
    }
    Ok(fuels)
}

impl FurnaceData {
    pub(super) fn load(
        jar: &Jar<'_>,
        items: &Items,
        tags: &ItemTags,
        blocks: &Blocks,
    ) -> Result<Self, OfficialError> {
        let recipes = load_recipes(jar, items, tags)?;
        let mut by_input: [BTreeMap<_, _>; 3] = std::array::from_fn(|_| BTreeMap::new());
        for (family, recipes) in recipes.iter().enumerate() {
            for (index, recipe) in recipes.iter().enumerate() {
                for &item in &recipe.inputs {
                    if by_input[family].insert(item, index).is_some() {
                        return Err(invalid(format!(
                            "ambiguous official cooking family {family} input {item:?}"
                        )));
                    }
                }
            }
        }
        if by_input.each_ref().map(BTreeMap::len) != [163, 62, 9] {
            return Err(invalid("official cooking family input count mismatch"));
        }
        let fuels = load_fuels(jar, items, blocks)?;
        Ok(Self {
            recipes,
            by_input,
            fuels,
        })
    }
}

impl OfficialData {
    pub fn smelting_recipes(&self) -> &[OfficialSmeltingRecipe] {
        self.cooking_recipes(FurnaceKind::Furnace)
    }

    pub fn smelting_recipe_for(&self, input: ItemId) -> Option<&OfficialSmeltingRecipe> {
        self.cooking_recipe_for(FurnaceKind::Furnace, input)
    }

    pub fn cooking_recipes(&self, kind: FurnaceKind) -> &[OfficialSmeltingRecipe] {
        &self.furnace.recipes[kind.index()]
    }

    pub fn cooking_recipe_for(
        &self,
        kind: FurnaceKind,
        input: ItemId,
    ) -> Option<&OfficialSmeltingRecipe> {
        self.furnace.recipes[kind.index()].get(*self.furnace.by_input[kind.index()].get(&input)?)
    }

    /// Only pinned default item facts; modified stacks need separate resolution.
    pub fn cooking_fuel(&self, item: ItemId) -> Option<&OfficialCookingFuel> {
        self.furnace.fuels.get(&item)
    }

    /// Unknown registry items are never classified as known non-fuel.
    pub fn is_known_non_fuel(&self, item: ItemId) -> bool {
        self.items.name(item).is_some() && !self.furnace.fuels.contains_key(&item)
    }
}
