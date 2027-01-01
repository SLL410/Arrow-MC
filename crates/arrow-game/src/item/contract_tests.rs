//! Shared executable inventory behavior contract (R17/R20).
//! Run the same public-observation scenarios on both memory and engine stores.

use super::{
    ComponentPatchEntry, DamageOutcome, EnchantmentLevels, InventoryBox, InventoryError,
    InventoryRead, ItemComponents, ItemStack, ResourceKey, SlotIndex, TextComponent,
    ToolDamageResult,
};
use crate::types::{EnchantId, ItemId};
use serde_json::json;

pub trait InventoryContractStore: InventoryRead {
    fn set_slot(
        &mut self,
        slot: SlotIndex,
        item: Option<ItemStack>,
    ) -> Result<bool, InventoryError>;
    fn select_hotbar(&mut self, slot: SlotIndex) -> Result<bool, InventoryError>;
    fn give_item(
        &mut self,
        stack: ItemStack,
        max_stack: u16,
    ) -> Result<Option<ItemStack>, InventoryError>;
    fn clear(&mut self) -> Result<u64, InventoryError>;
    fn damage_held_tool(
        &mut self,
        delta: u32,
        max_damage: u32,
    ) -> Result<ToolDamageResult, InventoryError>;
}

impl InventoryContractStore for InventoryBox {
    fn set_slot(
        &mut self,
        slot: SlotIndex,
        item: Option<ItemStack>,
    ) -> Result<bool, InventoryError> {
        InventoryBox::set_slot(self, slot, item)
    }
    fn select_hotbar(&mut self, slot: SlotIndex) -> Result<bool, InventoryError> {
        InventoryBox::select_hotbar(self, slot)
    }
    fn give_item(
        &mut self,
        stack: ItemStack,
        max_stack: u16,
    ) -> Result<Option<ItemStack>, InventoryError> {
        InventoryBox::give_item(self, stack, max_stack)
    }
    fn clear(&mut self) -> Result<u64, InventoryError> {
        InventoryBox::clear(self)
    }
    fn damage_held_tool(
        &mut self,
        delta: u32,
        max_damage: u32,
    ) -> Result<ToolDamageResult, InventoryError> {
        InventoryBox::damage_held_tool(self, delta, max_damage)
    }
}

fn observe(store: &impl InventoryRead) -> Vec<Option<ItemStack>> {
    (0..41).map(|i| store.slot(SlotIndex(i)).cloned()).collect()
}

fn total_count(store: &impl InventoryRead) -> u64 {
    (0..41)
        .filter_map(|i| store.slot(SlotIndex(i)))
        .map(|stack| u64::from(stack.count))
        .sum()
}

fn content_revision_and_selection(store: &mut impl InventoryContractStore) {
    let initial = store.revision();
    let initial_epoch = store.tool_swap_epoch();
    let item = ItemStack::new(ItemId(1), 12);
    assert_eq!(store.set_slot(SlotIndex(0), Some(item.clone())), Ok(true));
    assert_eq!(store.slot(SlotIndex(0)), Some(&item));
    assert_eq!(store.revision(), initial.next());
    assert_eq!(store.tool_swap_epoch(), initial_epoch + 1);

    let revision = store.revision();
    assert_eq!(store.set_slot(SlotIndex(0), Some(item.clone())), Ok(false));
    assert_eq!(store.revision(), revision);
    assert_eq!(store.select_hotbar(SlotIndex(0)), Ok(false));
    assert_eq!(store.tool_swap_epoch(), initial_epoch + 1);

    assert_eq!(store.select_hotbar(SlotIndex(1)), Ok(true));
    assert_eq!(store.held_slot(), SlotIndex(1));
    assert!(store.held_item().is_none());
    assert_eq!(store.select_hotbar(SlotIndex(0)), Ok(true));
    assert_eq!(store.held_item(), Some(&item));
    assert_eq!(store.tool_swap_epoch(), initial_epoch + 3);
    assert_eq!(store.revision(), revision);

    // Same-slot A -> B -> A must invalidate a pending mining action even
    // though the selected index and final item value match the preimage.
    let epoch = store.tool_swap_epoch();
    let before_swap = store.revision();
    assert_eq!(
        store.set_slot(SlotIndex(0), Some(ItemStack::new(ItemId(2), 1))),
        Ok(true)
    );
    assert_eq!(store.set_slot(SlotIndex(0), Some(item.clone())), Ok(true));
    assert_eq!(store.held_item(), Some(&item));
    assert_eq!(store.tool_swap_epoch(), epoch + 2);
    assert_eq!(store.revision(), before_swap.next().next());

    // Unrelated slot changes do not change the held-tool epoch.
    let epoch = store.tool_swap_epoch();
    assert_eq!(
        store.set_slot(SlotIndex(1), Some(ItemStack::new(ItemId(2), 1))),
        Ok(true)
    );
    assert_eq!(store.set_slot(SlotIndex(1), None), Ok(true));
    assert_eq!(store.tool_swap_epoch(), epoch);

    let revision = store.revision();
    let snapshot = observe(store);
    assert_eq!(
        store.set_slot(SlotIndex(41), Some(item)),
        Err(InventoryError::InvalidSlot(SlotIndex(41)))
    );
    assert_eq!(
        store.set_slot(SlotIndex(0), Some(ItemStack::new(ItemId(1), 0))),
        Err(InventoryError::EmptyStack)
    );
    assert_eq!(
        store.select_hotbar(SlotIndex(9)),
        Err(InventoryError::InvalidHotbar(SlotIndex(9)))
    );
    assert_eq!(
        store.give_item(ItemStack::new(ItemId(1), 5), 0),
        Err(InventoryError::InvalidStackLimit)
    );
    assert_eq!(observe(store), snapshot);
    assert_eq!(store.revision(), revision);
    assert_eq!(store.held_slot(), SlotIndex(0));
    assert_eq!(store.tool_swap_epoch(), epoch);
}

fn transfer_conserves_count(store: &mut impl InventoryContractStore) {
    let prior = total_count(store);
    let revision = store.revision();
    let epoch = store.tool_swap_epoch();
    let incoming = ItemStack::new(ItemId(1), 600);
    let remainder = store.give_item(incoming.clone(), 16).expect("valid give");
    let remainder = remainder.expect("the storage capacity is deliberately exceeded");
    assert_eq!(remainder.item, incoming.item);
    assert_eq!(remainder.components, incoming.components);
    assert_eq!(total_count(store) + u64::from(remainder.count), prior + 600);
    assert_eq!(total_count(store), 36 * 16);
    assert_eq!(store.revision(), revision.next());
    assert_eq!(store.tool_swap_epoch(), epoch + 1);
    for index in 0..36 {
        assert_eq!(
            store.slot(SlotIndex(index)),
            Some(&ItemStack::new(ItemId(1), 16))
        );
    }
    for index in 36..41 {
        assert_eq!(store.slot(SlotIndex(index)), None);
    }

    let revision = store.revision();
    let snapshot = observe(store);
    assert_eq!(
        store.give_item(ItemStack::new(ItemId(2), 3), 16),
        Ok(Some(ItemStack::new(ItemId(2), 3)))
    );
    assert_eq!(observe(store), snapshot);
    assert_eq!(store.revision(), revision);
    assert_eq!(store.clear(), Ok(36 * 16));
    assert_eq!(store.tool_swap_epoch(), epoch + 2);
    assert_eq!(total_count(store), 0);
    let after_clear = revision.next();
    assert_eq!(store.revision(), after_clear);
    assert_eq!(store.clear(), Ok(0));
    assert_eq!(store.revision(), after_clear);
}

fn planned_wear_and_unknown_components(store: &mut impl InventoryContractStore) {
    let mut tool = ItemStack::new(ItemId(2), 1);
    tool.set_damage(2);
    tool.components.unknown_raw.insert(
        "minecraft:custom_data".into(),
        json!({"damage": 900, "sdk_unmapped": {"nested":[1,2]}}),
    );
    assert_eq!(tool.damage(), 2);
    assert_eq!(store.set_slot(SlotIndex(0), Some(tool.clone())), Ok(true));
    let revision = store.revision();
    let epoch = store.tool_swap_epoch();

    // A refused/cancelled plan is discarded. Prove that planning *would*
    // produce different wear but cannot write the actual inventory.
    // The engine's event cancellation and commit suppression are exercised
    // in its separate mining T2/T3 tests, not simulated in this storage suite.
    let plan = store.held_item().expect("tool").apply_damage(3, 10);
    match plan {
        DamageOutcome::Survived(result) => assert_eq!(result.damage(), 5),
        other => panic!("expected a real candidate, got {other:?}"),
    }
    assert_eq!(store.held_item(), Some(&tool));
    assert_eq!(store.revision(), revision);

    assert_eq!(
        store.damage_held_tool(3, 10),
        Ok(ToolDamageResult::Survived)
    );
    assert_eq!(store.held_item().expect("survived").damage(), 5);
    assert_eq!(
        store.held_item().expect("survived").components.unknown_raw,
        tool.components.unknown_raw
    );
    assert_eq!(store.revision(), revision.next());
    assert_eq!(store.tool_swap_epoch(), epoch);

    let mut patched = store.held_item().expect("survived").clone();
    let patch = ItemComponents {
        damage: ComponentPatchEntry::Add(7),
        custom_name: ComponentPatchEntry::Remove,
        ..ItemComponents::default()
    };
    patched.merge_sdk_patch(&patch);
    assert_eq!(patched.damage(), 7);
    assert_eq!(patched.components.custom_name, ComponentPatchEntry::Remove);
    assert_eq!(patched.components.unknown_raw, tool.components.unknown_raw);
    let wire = serde_json::to_value(&patched).expect("encode");
    let decoded: ItemStack = serde_json::from_value(wire).expect("decode");
    assert_eq!(decoded, patched);
    assert_eq!(store.set_slot(SlotIndex(0), Some(decoded)), Ok(true));

    let revision = store.revision();
    let epoch = store.tool_swap_epoch();
    assert_eq!(
        store.damage_held_tool(0, 10),
        Ok(ToolDamageResult::Unchanged)
    );
    assert_eq!(store.revision(), revision);
    assert_eq!(store.damage_held_tool(3, 10), Ok(ToolDamageResult::Broken));
    assert!(store.held_item().is_none());
    assert_eq!(store.revision(), revision.next());
    assert_eq!(store.tool_swap_epoch(), epoch + 1);
}

fn component_states_and_compatible_merges(store: &mut impl InventoryContractStore) {
    let unsupported = ResourceKey::new("custom:future/unknown");
    assert!(unsupported.is_valid());
    assert_eq!(unsupported.as_str(), "custom:future/unknown");
    let malformed = ResourceKey::new("UPPER:raw");
    assert!(!malformed.is_valid());
    assert_eq!(malformed.as_str(), "UPPER:raw");

    let mut item = ItemStack::new(ItemId(3), 2);
    item.components
        .unknown_raw
        .insert("custom:payload".into(), json!({"v": 1}));
    item.components.custom_name = ComponentPatchEntry::Add(TextComponent::Plain("A".into()));
    item.components.enchantments =
        ComponentPatchEntry::Add(EnchantmentLevels([(EnchantId(1), 3)].into_iter().collect()));
    assert_eq!(item.enchant_level(EnchantId(1)), 3);
    item.merge_sdk_patch(&ItemComponents::default());
    assert_eq!(item.enchant_level(EnchantId(1)), 3);
    assert_eq!(
        item.components.custom_name,
        ComponentPatchEntry::Add(TextComponent::Plain("A".into()))
    );

    let mut different = item.clone();
    different
        .components
        .unknown_raw
        .insert("custom:payload".into(), json!({"v": 2}));
    assert!(!item.can_stack_with(&different));
    let revision = store.revision();
    assert_eq!(store.set_slot(SlotIndex(0), Some(item.clone())), Ok(true));
    assert_eq!(store.revision(), revision.next());
    assert_eq!(store.give_item(different.clone(), 8), Ok(None));
    assert_eq!(store.slot(SlotIndex(0)), Some(&item));
    assert_eq!(store.slot(SlotIndex(1)), Some(&different));
    assert_eq!(store.give_item(item.clone(), 8), Ok(None));
    item.count = 4;
    assert_eq!(store.slot(SlotIndex(0)), Some(&item));
    assert_eq!(store.slot(SlotIndex(1)), Some(&different));
    assert_eq!(total_count(store), 6);

    let mut unbreakable = ItemStack::new(ItemId(2), 1);
    unbreakable.components.unbreakable = ComponentPatchEntry::Add(true);
    assert_eq!(unbreakable.apply_damage(10, 10), DamageOutcome::Unchanged);
    unbreakable.components.unbreakable = ComponentPatchEntry::Remove;
    unbreakable.components.damage = ComponentPatchEntry::Remove;
    assert_eq!(unbreakable.apply_damage(10, 10), DamageOutcome::Unchanged);
    assert_eq!(store.clear(), Ok(6));
}

fn official_merge_order(store: &mut impl InventoryContractStore) {
    let stack = ItemStack::new(ItemId(4), 6);
    for slot in [SlotIndex(0), SlotIndex(2), SlotIndex(40)] {
        assert_eq!(store.set_slot(slot, Some(stack.clone())), Ok(true));
    }
    assert_eq!(store.select_hotbar(SlotIndex(2)), Ok(true));
    let revision = store.revision();
    let epoch = store.tool_swap_epoch();
    assert_eq!(store.give_item(ItemStack::new(ItemId(4), 5), 8), Ok(None));
    assert_eq!(
        store.slot(SlotIndex(2)),
        Some(&ItemStack::new(ItemId(4), 8))
    );
    assert_eq!(
        store.slot(SlotIndex(40)),
        Some(&ItemStack::new(ItemId(4), 8))
    );
    assert_eq!(
        store.slot(SlotIndex(0)),
        Some(&ItemStack::new(ItemId(4), 7))
    );
    assert_eq!(store.slot(SlotIndex(1)), None);
    assert_eq!(store.revision(), revision.next());
    assert_eq!(store.tool_swap_epoch(), epoch + 1);
    assert_eq!(store.clear(), Ok(23));
}

/// The same observable laws must pass on every fresh implementation.
pub fn run_inventory_contract<S: InventoryContractStore>(mut store: S) {
    assert_eq!(total_count(&store), 0);
    assert_eq!(store.held_slot(), SlotIndex(0));
    content_revision_and_selection(&mut store);
    transfer_conserves_count(&mut store);
    planned_wear_and_unknown_components(&mut store);
    component_states_and_compatible_merges(&mut store);
    official_merge_order(&mut store);
}

#[cfg(test)]
mod tests {
    #[test]
    fn inventory_box_obeys_shared_contract() {
        use super::{InventoryBox, InventoryRead, ItemId, ItemStack, SlotIndex};
        super::run_inventory_contract(InventoryBox::new());

        // The exported planner must return the same native give order without
        // mutating a real slot, revision, or selected-slot epoch.
        let mut inventory = InventoryBox::new();
        for slot in [SlotIndex(0), SlotIndex(2), SlotIndex(40)] {
            inventory
                .set_slot(slot, Some(ItemStack::new(ItemId(4), 6)))
                .expect("slot");
        }
        inventory.select_hotbar(SlotIndex(2)).expect("select");
        let snapshot = inventory.snapshot_slots();
        let revision = inventory.revision();
        let epoch = inventory.tool_swap_epoch();
        let incoming = ItemStack::new(ItemId(4), 5);
        let (changes, remainder) = inventory.plan_give_item(incoming.clone(), 8).expect("plan");
        assert_eq!(
            changes,
            vec![
                (SlotIndex(2), ItemStack::new(ItemId(4), 8)),
                (SlotIndex(40), ItemStack::new(ItemId(4), 8)),
                (SlotIndex(0), ItemStack::new(ItemId(4), 7)),
            ]
        );
        assert_eq!(remainder, None);
        assert_eq!(inventory.snapshot_slots(), snapshot);
        assert_eq!(inventory.revision(), revision);
        assert_eq!(inventory.tool_swap_epoch(), epoch);
        assert_eq!(inventory.give_item(incoming, 8), Ok(None));
        for (slot, item) in changes {
            assert_eq!(inventory.slot(slot), Some(&item));
        }
    }
}
