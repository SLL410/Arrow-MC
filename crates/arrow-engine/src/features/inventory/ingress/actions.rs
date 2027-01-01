//! Wire item conversion and generation-fenced inventory action dispatch.

use arrow_game::change::{
    MutationCause, PlannedTx, PlannedTxBuilder, Precondition, Reject, RejectCode, ResyncHint,
    StateOp,
};
use arrow_game::item::{
    ComponentPatchEntry, EnchantmentLevels, InventoryRead, ItemComponents, ItemStack, TextComponent,
};
use arrow_game::types::{ConnGen, EnchantId, GameMode, ItemId, ItemRead, PlayerId};
use arrow_protocol::generated::registries::data_component_type;
use arrow_protocol::packets::inventory::{
    DataComponent, DataComponentPatch, ItemStack as WireItemStack, NetworkNbt, SetCarriedItemC2S,
    component_ids,
};
use arrow_protocol::{NbtTag, ProtocolError};
use bytes::BytesMut;
use serde_json::{Value, json};

use crate::flow::{CommitExecutor, FlowOutcome, FlowRunner, PostEventHook, PreEventHook};
use crate::official::OfficialData;
use crate::state::player::{PlayerRecord, PlayerStore};

use super::click::plan_container_click;
use super::{CreativeSlot, InventoryIngress, player_menu_slot};

/// N2 wire adapter errors must be propagated into the actual flow rejection
/// and current inventory resynchronization, not ignored or replaced with air.
#[derive(Debug, thiserror::Error)]
pub enum ItemWireError {
    #[error("unknown official item {0:?}")]
    UnknownItem(ItemId),
    #[error("invalid effective max stack size")]
    InvalidMaxStack,
    #[error("invalid wire item ID or count")]
    InvalidStack,
    #[error("item count exceeds effective max stack")]
    StackLimitExceeded,
    #[error("an item cannot be both damageable and stackable")]
    InvalidDamageStackCombination,
    #[error("cannot represent present minecraft:air as an occupied slot")]
    PresentAir,
    #[error("malformed component {0}")]
    MalformedComponent(String),
    #[error("unsupported component {0}")]
    UnsupportedComponent(String),
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
}

/// D-007: validate a real stack's explicit max-stack-size component; otherwise
/// use the immutable official item prototype. A malformed override never
/// silently falls back, and a custom value cannot make an unknown item valid.
pub fn effective_max_stack(
    stack: &ItemStack,
    official: &impl ItemRead,
) -> Result<u16, ItemWireError> {
    let base = official
        .max_stack_size(stack.item)
        .ok_or(ItemWireError::UnknownItem(stack.item))?;
    let limit = match stack.components.unknown_raw.get("minecraft:max_stack_size") {
        Some(value) => value
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .ok_or(ItemWireError::InvalidMaxStack)?,
        None => base,
    };
    if !(1..=99).contains(&limit) {
        return Err(ItemWireError::InvalidMaxStack);
    }
    Ok(limit)
}

// Exact D-007/R-199 durable representation for unmodeled typed components.
// Never silently reinterpret a user's existing opaque JSON as protocol bytes.
const OPAQUE_WIRE: &str = "arrow_protocol_777_hex";
const OPAQUE_REMOVED: &str = "arrow_protocol_777_removed";
const MAX_STACK_KEY: &str = "minecraft:max_stack_size";

fn component_key(id: i32) -> Result<&'static str, ItemWireError> {
    data_component_type::by_id(id)
        .ok_or_else(|| ItemWireError::MalformedComponent(format!("unregistered component {id}")))
}

fn modeled_component(id: i32) -> bool {
    matches!(
        id,
        component_ids::DAMAGE
            | component_ids::MAX_DAMAGE
            | component_ids::UNBREAKABLE
            | component_ids::CUSTOM_NAME
            | component_ids::ENCHANTMENTS
    )
}

fn malformed(key: &str) -> ItemWireError {
    ItemWireError::MalformedComponent(key.to_owned())
}

fn unsupported(key: &str) -> ItemWireError {
    ItemWireError::UnsupportedComponent(key.to_owned())
}

/// N2 does not implement the official contained-item size/weight rules for
/// nonempty nested containers, bundles, or projectile charges. Retain existing
/// game raw data on an encode failure; never silently omit a component.
fn reject_unsupported_nested(component: &DataComponent) -> Result<(), ItemWireError> {
    let nonempty = match component {
        DataComponent::Container(items) => items.iter().any(Option::is_some),
        DataComponent::BundleContents(items) => !items.is_empty(),
        DataComponent::ChargedProjectiles(items) => !items.is_empty(),
        _ => false,
    };
    if nonempty {
        return Err(unsupported(component_key(component.id())?));
    }
    Ok(())
}

fn opaque_value(component: &DataComponent) -> Result<Value, ItemWireError> {
    reject_unsupported_nested(component)?;
    let mut bytes = BytesMut::new();
    component.write_typed(&mut bytes)?;
    Ok(json!({ (OPAQUE_WIRE): hex::encode(bytes) }))
}

/// Real ordered MC 26.3 dynamic enchantment registry supplied by W8. The
/// index and named lookup must agree; never map protocol numbers by constants.
fn checked_enchantment(wire_id: i32, official: &OfficialData) -> Result<EnchantId, ItemWireError> {
    let key = "minecraft:enchantments";
    let index = usize::try_from(wire_id).map_err(|_| malformed(key))?;
    let registry = official
        .config_registries()
        .iter()
        .find(|registry| registry.registry_id.as_str() == "minecraft:enchantment")
        .ok_or_else(|| unsupported(key))?;
    let entry = registry.entries.get(index).ok_or_else(|| malformed(key))?;
    if entry.data.is_none() {
        return Err(unsupported(key));
    }
    let id = official
        .enchantment_by_name(entry.id.as_str())
        .ok_or_else(|| malformed(key))?;
    if i32::from(id.0) != wire_id {
        return Err(malformed(key));
    }
    Ok(id)
}

fn decode_components(
    patch: &DataComponentPatch,
    official: &OfficialData,
) -> Result<ItemComponents, ItemWireError> {
    // The production wire codec validates limits, duplicate IDs, and component
    // payloads even when this adapter receives a programmatically built packet.
    patch.encode(&mut BytesMut::new())?;
    let mut components = ItemComponents::default();
    for component in &patch.added {
        let key = component_key(component.id())?;
        match component {
            DataComponent::Damage(value) => {
                components.damage =
                    ComponentPatchEntry::Add(u32::try_from(*value).map_err(|_| malformed(key))?);
            }
            DataComponent::MaxDamage(value) => {
                let value = u32::try_from(*value).map_err(|_| malformed(key))?;
                if value == 0 {
                    return Err(malformed(key));
                }
                components.max_damage = ComponentPatchEntry::Add(value);
            }
            DataComponent::Unbreakable => {
                components.unbreakable = ComponentPatchEntry::Add(true);
            }
            DataComponent::CustomName(nbt) => {
                let NbtTag::String(name) = nbt.to_nbt_tag()? else {
                    return Err(unsupported(key));
                };
                // Reject even a plain name if the game representation cannot
                // reproduce its validated Network-NBT payload exactly.
                let restored = NetworkNbt::from_nbt_tag(&NbtTag::String(name.clone()))?;
                if restored.as_bytes() != nbt.as_bytes() {
                    return Err(unsupported(key));
                }
                components.custom_name = ComponentPatchEntry::Add(TextComponent::Plain(name));
            }
            DataComponent::Enchantments(levels) => {
                let mut mapped = EnchantmentLevels::default();
                for &(id, level) in levels {
                    let id = checked_enchantment(id, official)?;
                    let level = u16::try_from(level).map_err(|_| malformed(key))?;
                    if mapped.0.insert(id, level).is_some() {
                        return Err(malformed(key));
                    }
                }
                components.enchantments = ComponentPatchEntry::Add(mapped);
            }
            DataComponent::MaxStackSize(value) => {
                if !(1..=99).contains(value) {
                    return Err(ItemWireError::InvalidMaxStack);
                }
                components
                    .unknown_raw
                    .insert(MAX_STACK_KEY.into(), json!(value));
            }
            other => {
                components
                    .unknown_raw
                    .insert(key.to_owned(), opaque_value(other)?);
            }
        }
    }
    for id in &patch.removed {
        let key = component_key(*id)?;
        match *id {
            component_ids::DAMAGE => components.damage = ComponentPatchEntry::Remove,
            component_ids::MAX_DAMAGE => components.max_damage = ComponentPatchEntry::Remove,
            component_ids::UNBREAKABLE => components.unbreakable = ComponentPatchEntry::Remove,
            component_ids::CUSTOM_NAME => components.custom_name = ComponentPatchEntry::Remove,
            component_ids::ENCHANTMENTS => components.enchantments = ComponentPatchEntry::Remove,
            component_ids::MAX_STACK_SIZE => return Err(ItemWireError::InvalidMaxStack),
            _ => {
                components
                    .unknown_raw
                    .insert(key.to_owned(), json!({ (OPAQUE_REMOVED): true }));
            }
        }
    }
    Ok(components)
}

fn encode_entry<T>(
    entry: &ComponentPatchEntry<T>,
    id: i32,
    patch: &mut DataComponentPatch,
    build: impl FnOnce(&T) -> Result<DataComponent, ItemWireError>,
) -> Result<(), ItemWireError> {
    match entry {
        ComponentPatchEntry::Inherit => {}
        ComponentPatchEntry::Remove => patch.removed.push(id),
        ComponentPatchEntry::Add(value) => {
            let component = build(value)?;
            if component.id() != id {
                return Err(malformed(component_key(id)?));
            }
            patch.added.push(component);
        }
    }
    Ok(())
}

fn encode_opaque(
    key: &str,
    value: &Value,
    patch: &mut DataComponentPatch,
) -> Result<(), ItemWireError> {
    let id = data_component_type::by_name(key).ok_or_else(|| unsupported(key))?;
    if component_key(id)? != key || modeled_component(id) {
        // Require a canonical key; reject modeled-field aliases or duplicates
        // rather than overriding an authoritative typed field.
        return Err(malformed(key));
    }
    if id == component_ids::MAX_STACK_SIZE {
        let limit = value
            .as_u64()
            .and_then(|n| i32::try_from(n).ok())
            .filter(|n| (1..=99).contains(n))
            .ok_or(ItemWireError::InvalidMaxStack)?;
        patch.added.push(DataComponent::MaxStackSize(limit));
        return Ok(());
    }
    let object = value.as_object().ok_or_else(|| unsupported(key))?;
    if object.len() != 1 {
        return Err(unsupported(key));
    }
    if object.get(OPAQUE_REMOVED).and_then(Value::as_bool) == Some(true) {
        patch.removed.push(id);
        return Ok(());
    }
    let encoded = object
        .get(OPAQUE_WIRE)
        .and_then(Value::as_str)
        .ok_or_else(|| unsupported(key))?;
    let bytes = hex::decode(encoded).map_err(|_| malformed(key))?;
    if hex::encode(&bytes) != encoded {
        return Err(malformed(key));
    }
    let component = DataComponent::decode_typed_exact(&bytes)?;
    reject_unsupported_nested(&component)?;
    if component.id() != id {
        return Err(malformed(key));
    }
    let mut restored = BytesMut::new();
    component.write_typed(&mut restored)?;
    if restored.as_ref() != bytes.as_slice() {
        return Err(malformed(key));
    }
    patch.added.push(component);
    Ok(())
}

fn encode_components(
    components: &ItemComponents,
    official: &OfficialData,
) -> Result<DataComponentPatch, ItemWireError> {
    let mut patch = DataComponentPatch::default();
    encode_entry(
        &components.damage,
        component_ids::DAMAGE,
        &mut patch,
        |value| {
            let value = i32::try_from(*value).map_err(|_| malformed("minecraft:damage"))?;
            Ok(DataComponent::Damage(value))
        },
    )?;
    encode_entry(
        &components.max_damage,
        component_ids::MAX_DAMAGE,
        &mut patch,
        |value| {
            let value = i32::try_from(*value).map_err(|_| malformed("minecraft:max_damage"))?;
            if value == 0 {
                return Err(malformed("minecraft:max_damage"));
            }
            Ok(DataComponent::MaxDamage(value))
        },
    )?;
    encode_entry(
        &components.unbreakable,
        component_ids::UNBREAKABLE,
        &mut patch,
        |value| {
            if *value {
                Ok(DataComponent::Unbreakable)
            } else {
                Err(unsupported("minecraft:unbreakable"))
            }
        },
    )?;
    encode_entry(
        &components.custom_name,
        component_ids::CUSTOM_NAME,
        &mut patch,
        |name| {
            let TextComponent::Plain(name) = name else {
                return Err(unsupported("minecraft:custom_name"));
            };
            Ok(DataComponent::CustomName(NetworkNbt::from_nbt_tag(
                &NbtTag::String(name.clone()),
            )?))
        },
    )?;
    encode_entry(
        &components.enchantments,
        component_ids::ENCHANTMENTS,
        &mut patch,
        |levels| {
            let mut wire = Vec::with_capacity(levels.0.len());
            for (&id, &level) in &levels.0 {
                let wire_id = i32::from(id.0);
                if checked_enchantment(wire_id, official)? != id {
                    return Err(malformed("minecraft:enchantments"));
                }
                wire.push((wire_id, i32::from(level)));
            }
            Ok(DataComponent::Enchantments(wire))
        },
    )?;
    for (key, value) in &components.unknown_raw {
        encode_opaque(key, value, &mut patch)?;
    }
    // Validate the final exact patch using the established protocol codec.
    patch.encode(&mut BytesMut::new())?;
    Ok(patch)
}

/// Official ItemStack.validateStrict/validateComponents (R-237), on the
/// effective component set, not just the incoming patch. MAX_DAMAGE presence
/// is independent from whether damage can be applied through UNBREAKABLE.
fn validate_stack(stack: &ItemStack, official: &OfficialData) -> Result<u16, ItemWireError> {
    let name = official
        .item_name(stack.item)
        .ok_or(ItemWireError::UnknownItem(stack.item))?;
    if name == "minecraft:air" {
        return Err(ItemWireError::PresentAir);
    }
    if stack.count == 0 {
        return Err(ItemWireError::InvalidStack);
    }
    let max_stack = effective_max_stack(stack, official)?;
    if stack.count > max_stack {
        return Err(ItemWireError::StackLimitExceeded);
    }
    let has_max_damage = match &stack.components.max_damage {
        ComponentPatchEntry::Inherit => official.max_damage(stack.item).is_some(),
        ComponentPatchEntry::Add(value) => {
            if *value == 0 {
                return Err(malformed("minecraft:max_damage"));
            }
            true
        }
        ComponentPatchEntry::Remove => false,
    };
    if has_max_damage && max_stack > 1 {
        return Err(ItemWireError::InvalidDamageStackCombination);
    }
    Ok(max_stack)
}

/// Resolve a real decoded wire slot to the authoritative game representation.
/// Unsupported/malformed input is a rejection, not a zero-item substitute.
pub fn wire_to_game_stack(
    wire: &WireItemStack,
    official: &OfficialData,
) -> Result<Option<ItemStack>, ItemWireError> {
    let WireItemStack::Present {
        count,
        item_id,
        patch,
    } = wire
    else {
        return Ok(None);
    };
    let item = ItemId(u32::try_from(*item_id).map_err(|_| ItemWireError::InvalidStack)?);
    let count = u16::try_from(*count).map_err(|_| ItemWireError::InvalidStack)?;
    if count == 0 {
        return Err(ItemWireError::InvalidStack);
    }
    let mut stack = ItemStack::new(item, count);
    stack.components = decode_components(patch, official)?;
    validate_stack(&stack, official)?;
    Ok(Some(stack))
}

/// Use the same adapter for actual outbound slot/drop state. An unsupported
/// external unknown_raw value remains untouched in the game stack and fails
/// explicitly instead of silently emitting a lossy item.
pub fn game_to_wire_stack(
    stack: Option<&ItemStack>,
    official: &OfficialData,
) -> Result<WireItemStack, ItemWireError> {
    let Some(stack) = stack else {
        return Ok(WireItemStack::Empty);
    };
    validate_stack(stack, official)?;
    let item_id = i32::try_from(stack.item.0).map_err(|_| ItemWireError::InvalidStack)?;
    let patch = encode_components(&stack.components, official)?;
    Ok(WireItemStack::Present {
        count: i32::from(stack.count),
        item_id,
        patch,
    })
}

/// R-230 creative changes use the same actual same-generation record as the
/// other ingress plans; validate the actual mode and wire item before commit.
fn plan_creative_slot(
    player: PlayerId,
    conn_gen: ConnGen,
    record: &PlayerRecord,
    packet: &CreativeSlot,
    official: &OfficialData,
) -> Result<PlannedTx, Reject> {
    let resync = ResyncHint::PlayerInventory(player);
    if record.mode() != GameMode::Creative {
        return Err(Reject::new(
            RejectCode::PermissionDenied,
            "creative slot mutation requires creative game mode",
            Some(resync),
        ));
    }
    let slot = player_menu_slot(packet.slot_num).ok_or_else(|| {
        Reject::new(
            RejectCode::InvalidInput,
            "unsupported player inventory menu slot",
            Some(resync.clone()),
        )
    })?;
    let item = wire_to_game_stack(&packet.item_stack, official).map_err(|error| {
        Reject::new(
            RejectCode::InvalidInput,
            format!("invalid creative slot: {error}"),
            Some(resync.clone()),
        )
    })?;
    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    plan.resync(resync)
        .require(Precondition::ConnGenIs {
            player,
            expected: conn_gen,
        })
        .require(Precondition::InventoryRevIs {
            player,
            expected: record.inventory().revision(),
        })
        .require(Precondition::PlayerAbilitiesAre {
            player,
            mode: GameMode::Creative,
            allow_flight: record.allow_flight(),
        });
    plan.push(StateOp::SetPlayerSlot { player, slot, item })?;
    Ok(plan.build())
}

fn player_for_ingress(
    players: &PlayerStore,
    player: PlayerId,
    generation: ConnGen,
) -> Result<&PlayerRecord, Reject> {
    players
        .get(player)
        .filter(|record| record.conn_gen() == generation)
        .ok_or_else(|| {
            Reject::new(
                RejectCode::StalePrecondition,
                "stale inventory connection",
                None, // never resync a replacement connection for an old input
            )
        })
}

fn plan_hotbar_selection(
    player: PlayerId,
    generation: ConnGen,
    record: &PlayerRecord,
    packet: &SetCarriedItemC2S,
) -> Result<PlannedTx, Reject> {
    let resync = ResyncHint::PlayerInventory(player);
    let slot = u8::try_from(packet.slot)
        .ok()
        .filter(|slot| *slot < 9)
        .ok_or_else(|| {
            Reject::new(
                RejectCode::InvalidInput,
                "invalid hotbar slot",
                Some(resync.clone()),
            )
        })?;
    let inventory = record.inventory();
    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    plan.resync(resync)
        .require(Precondition::ConnGenIs {
            player,
            expected: generation,
        })
        .require(Precondition::ToolEpochIs {
            player,
            slot: inventory.held_slot(),
            expected: inventory.tool_swap_epoch(),
        });
    plan.push(StateOp::SelectPlayerHotbar { player, slot })?;
    Ok(plan.build())
}

/// Single typed entry point for the three decoded inventory ingress actions.
/// Resolve the current same-generation owner exactly once, then enter the
/// common flow for all valid plans and fail-closed rejections alike.
pub fn run_inventory_ingress<H: PreEventHook + PostEventHook>(
    executor: &mut CommitExecutor<'_>,
    player: PlayerId,
    generation: ConnGen,
    action: &InventoryIngress,
    official: &OfficialData,
    hooks: &mut H,
) -> FlowOutcome {
    let plan =
        player_for_ingress(executor.players(), player, generation).and_then(
            |record| match action {
                InventoryIngress::SelectHotbar(packet) => {
                    plan_hotbar_selection(player, generation, record, packet)
                }
                InventoryIngress::CreativeSlot(packet) => {
                    plan_creative_slot(player, generation, record, packet, official)
                }
                InventoryIngress::ContainerClick(packet) => {
                    plan_container_click(player, generation, record, packet, official)
                }
            },
        );
    FlowRunner::run(executor, plan, hooks)
}
