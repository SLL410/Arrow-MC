//! Independent N3-3 contracts: sealed SlotBox content/revision semantics and
//! the real pinned MC 26.3 block-entity type lookup. The prior mutable lookup
//! is used only as the explicitly authorized migration parity oracle.

use std::{collections::BTreeSet, path::Path};

use arrow_engine::official::OfficialData;
use arrow_game::{
    item::{
        ComponentPatchEntry, ItemStack, TextComponent,
        slot_box::{SlotBox, SlotBoxError},
    },
    types::{BlockStateId, ItemId},
};

// Real pinned 26.3 item-registry IDs. Pure SlotBox takes the effective
// caller-provided stack limit; it has no official-data or container I/O.
const STONE: ItemId = ItemId(1);
const DIRT: ItemId = ItemId(55);
const STACK_LIMIT: u16 = 64;

fn stone(count: u16) -> ItemStack {
    ItemStack::new(STONE, count)
}

fn named_stone(count: u16) -> ItemStack {
    let mut stack = stone(count);
    stack.components.custom_name =
        ComponentPatchEntry::Add(TextComponent::Plain("Kept separate".into()));
    stack
}

fn snapshot(slots: &SlotBox) -> (Vec<Option<ItemStack>>, u64) {
    (slots.snapshot_slots(), slots.revision())
}

#[test]
fn t1_slot_box_capacity_revision_split_and_exact_acceptance() {
    assert!(matches!(
        SlotBox::new(0),
        Err(SlotBoxError::InvalidCapacity)
    ));
    assert!(matches!(
        SlotBox::new(257),
        Err(SlotBoxError::InvalidCapacity)
    ));
    for capacity in [1, 41, 27, 5, 3, 256] {
        let slots = SlotBox::new(capacity).unwrap();
        assert_eq!(slots.capacity(), capacity);
        assert_eq!(slots.revision(), 0);
        assert_eq!(slots.snapshot_slots(), vec![None; capacity]);
        assert!(slots.iter().next().is_none());
    }

    let mut slots = SlotBox::new(3).unwrap();
    assert_eq!(slots.set_slot(0, None), Ok(false));
    assert_eq!(slots.revision(), 0);
    let initial = named_stone(5);
    assert_eq!(slots.set_slot(1, Some(initial.clone())), Ok(true));
    assert_eq!(slots.revision(), 1);
    assert_eq!(slots.set_slot(1, Some(initial.clone())), Ok(false));
    assert_eq!(slots.revision(), 1);
    let view: &ItemStack = slots.slot(1).unwrap();
    assert_eq!(view, &initial);
    assert_eq!(slots.iter().collect::<Vec<_>>(), vec![(1, &initial)]);
    assert_eq!(slots.count_item(STONE), 5);

    // A detached snapshot is not an authoritative mutable slot reference.
    let mut detached = slots.snapshot_slots();
    detached[1] = None;
    assert_eq!(slots.slot(1), Some(&initial));
    assert_eq!(slots.revision(), 1);

    let before = snapshot(&slots);
    // Entire incoming must fit, rather than accepting a partial transfer.
    assert_eq!(
        slots.can_accept_exact(1, &named_stone(59), STACK_LIMIT),
        Ok(true)
    );
    assert_eq!(
        slots.can_accept_exact(1, &named_stone(60), STACK_LIMIT),
        Ok(false)
    );
    assert_eq!(slots.can_accept_exact(1, &stone(1), STACK_LIMIT), Ok(false));
    assert_eq!(slots.can_accept_exact(0, &stone(64), STACK_LIMIT), Ok(true));
    assert_eq!(
        slots.can_accept_exact(0, &stone(65), STACK_LIMIT),
        Ok(false)
    );
    assert!(matches!(
        slots.can_accept_exact(3, &stone(1), STACK_LIMIT),
        Err(SlotBoxError::OutOfBounds {
            index: 3,
            capacity: 3
        })
    ));
    assert_eq!(
        slots.can_accept_exact(0, &stone(0), STACK_LIMIT),
        Err(SlotBoxError::InvalidCount)
    );
    assert_eq!(
        slots.can_accept_exact(0, &stone(1), 0),
        Err(SlotBoxError::InvalidStackLimit)
    );
    assert_eq!(
        slots.set_slot(1, Some(stone(0))),
        Err(SlotBoxError::InvalidCount)
    );
    assert_eq!(snapshot(&slots), before);

    // Odd counts round the taken half up and keep all component metadata.
    assert_eq!(slots.split_half(1), Ok(Some(named_stone(3))));
    assert_eq!(slots.slot(1), Some(&named_stone(2)));
    assert_eq!(slots.revision(), 2);
    assert_eq!(slots.take_slot(1), Ok(Some(named_stone(2))));
    assert_eq!(slots.slot(1), None);
    assert_eq!(slots.revision(), 3);
    assert_eq!(slots.split_half(1), Ok(None));
    assert_eq!(slots.take_slot(1), Ok(None));
    assert_eq!(slots.revision(), 3);
    assert_eq!(slots.set_slot(2, Some(named_stone(1))), Ok(true));
    assert_eq!(slots.revision(), 4);
    assert_eq!(slots.split_half(2), Ok(Some(named_stone(1))));
    assert_eq!(slots.slot(2), None);
    assert_eq!(slots.revision(), 5);
    assert_eq!(slots.count_item(STONE), 0);
}

#[test]
fn t1_slot_box_insert_merges_before_empty_and_conserves_leftover() {
    let mut slots = SlotBox::new(5).unwrap();
    let separate = named_stone(1);
    assert_eq!(slots.set_slot(1, Some(stone(60))), Ok(true));
    assert_eq!(slots.set_slot(3, Some(stone(61))), Ok(true));
    assert_eq!(slots.set_slot(4, Some(separate.clone())), Ok(true));
    let before = slots.count_item(STONE);
    let revision = slots.revision();

    // Empty slot 0 is earlier than partial slot 1, but merging must win.
    assert_eq!(slots.insert_stack(&stone(5), STACK_LIMIT), Ok(None));
    assert_eq!(
        slots.snapshot_slots(),
        vec![
            None,
            Some(stone(64)),
            None,
            Some(stone(62)),
            Some(separate.clone())
        ]
    );
    assert_eq!(slots.count_item(STONE), before + 5);
    assert_eq!(slots.revision(), revision + 1);

    // Fill the remaining existing partial first, then both empty slots.
    // A bulk incoming value may exceed max_stack; each destination cannot.
    let incoming = stone(160);
    let before = slots.count_item(STONE);
    let revision = slots.revision();
    let leftover = slots
        .insert_stack(&incoming, STACK_LIMIT)
        .unwrap()
        .expect("last 30 remain");
    assert_eq!(leftover, stone(30));
    assert_eq!(incoming, stone(160)); // borrowed input remains intact
    assert_eq!(
        slots.snapshot_slots(),
        vec![
            Some(stone(64)),
            Some(stone(64)),
            Some(stone(64)),
            Some(stone(64)),
            Some(separate)
        ]
    );
    assert_eq!(
        slots.count_item(STONE) + u32::from(leftover.count),
        before + u32::from(incoming.count)
    );
    assert_eq!(slots.revision(), revision + 1);

    // A full box returns precisely the entire remainder without extra revision.
    let before = snapshot(&slots);
    assert_eq!(
        slots.insert_stack(&leftover, STACK_LIMIT),
        Ok(Some(leftover.clone()))
    );
    assert_eq!(
        slots.insert_stack(&stone(0), STACK_LIMIT),
        Err(SlotBoxError::InvalidCount)
    );
    assert_eq!(
        slots.insert_stack(&stone(1), 0),
        Err(SlotBoxError::InvalidStackLimit)
    );
    assert_eq!(snapshot(&slots), before);
}

#[test]
fn t2_slot_box_atomic_move_between_conserves_both_owners() {
    let mut source = SlotBox::new(3).unwrap();
    let mut destination = SlotBox::new(4).unwrap();
    assert_eq!(source.set_slot(0, Some(stone(10))), Ok(true));
    assert_eq!(destination.set_slot(0, Some(stone(62))), Ok(true));
    assert_eq!(
        destination.set_slot(1, Some(ItemStack::new(DIRT, 4))),
        Ok(true)
    );
    assert_eq!(destination.set_slot(2, Some(named_stone(1))), Ok(true));
    let total = source.count_item(STONE) + destination.count_item(STONE);
    let (src_rev, dst_rev) = (source.revision(), destination.revision());

    assert_eq!(
        source.move_between(0, &mut destination, 0, 5, STACK_LIMIT),
        Ok(2)
    );
    assert_eq!(source.slot(0), Some(&stone(8)));
    assert_eq!(destination.slot(0), Some(&stone(64)));
    assert_eq!(
        (source.revision(), destination.revision()),
        (src_rev + 1, dst_rev + 1)
    );
    assert_eq!(
        source.count_item(STONE) + destination.count_item(STONE),
        total
    );

    // Both different item IDs and same ID with different components reject.
    // Full compatible, zero requested, and empty source are genuine no-ops.
    let before = (snapshot(&source), snapshot(&destination));
    for dst_index in [1, 2] {
        assert_eq!(
            source.move_between(0, &mut destination, dst_index, 1, STACK_LIMIT),
            Err(SlotBoxError::IncompatibleStack)
        );
        assert_eq!((snapshot(&source), snapshot(&destination)), before);
    }
    assert_eq!(
        source.move_between(0, &mut destination, 0, 1, STACK_LIMIT),
        Ok(0)
    );
    assert_eq!(
        source.move_between(0, &mut destination, 1, 0, STACK_LIMIT),
        Ok(0)
    );
    assert_eq!(
        source.move_between(1, &mut destination, 3, 1, STACK_LIMIT),
        Ok(0)
    );
    assert!(matches!(
        source.move_between(0, &mut destination, 4, 1, STACK_LIMIT),
        Err(SlotBoxError::OutOfBounds {
            index: 4,
            capacity: 4
        })
    ));
    assert_eq!(
        source.move_between(0, &mut destination, 3, 1, 0),
        Err(SlotBoxError::InvalidStackLimit)
    );
    assert_eq!((snapshot(&source), snapshot(&destination)), before);

    // Requested quantity bounds the transfer into an empty destination.
    let (src_rev, dst_rev) = (source.revision(), destination.revision());
    assert_eq!(
        source.move_between(0, &mut destination, 3, 3, STACK_LIMIT),
        Ok(3)
    );
    assert_eq!(source.slot(0), Some(&stone(5)));
    assert_eq!(destination.slot(3), Some(&stone(3)));
    assert_eq!(
        (source.revision(), destination.revision()),
        (src_rev + 1, dst_rev + 1)
    );
    assert_eq!(
        source.count_item(STONE) + destination.count_item(STONE),
        total
    );

    // Requesting more than remains drains exactly the source, not a phantom
    // zero-count stack, and does not touch either incompatible item.
    assert_eq!(
        source.move_between(0, &mut destination, 3, 99, STACK_LIMIT),
        Ok(5)
    );
    assert_eq!(source.slot(0), None);
    assert_eq!(
        destination.snapshot_slots(),
        vec![
            Some(stone(64)),
            Some(ItemStack::new(DIRT, 4)),
            Some(named_stone(1)),
            Some(stone(8))
        ]
    );
    assert_eq!(
        (source.revision(), destination.revision()),
        (src_rev + 2, dst_rev + 2)
    );
    assert_eq!(
        source.count_item(STONE) + destination.count_item(STONE),
        total
    );
    assert_eq!(source.count_item(DIRT) + destination.count_item(DIRT), 4);
}

#[test]
fn t2_official_block_entity_registry_and_all_35723_state_parity() {
    // Same pinned asset resolver as t2_official_and_config.rs. OfficialData
    // validates real JAR/report/capture hashes at load; no partial fallback.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let official =
        OfficialData::load_from_env_or_root(root).expect("pinned official 26.3 assets required");
    assert_eq!(official.block_entity_type_count(), 49);
    let mut type_names = BTreeSet::new();
    for id in 0..49 {
        let name = official
            .block_entity_type_name(id)
            .expect("dense registered BE type");
        assert!(type_names.insert(name));
        assert_eq!(official.block_entity_type_id(name), Some(id));
    }
    assert_eq!(type_names.len(), 49);
    assert_eq!(official.block_entity_type_name(-1), None);
    assert_eq!(official.block_entity_type_name(49), None);
    assert_eq!(
        official.block_entity_type_id("minecraft:not_a_block_entity_type"),
        None
    );

    // Exact names from the pinned registry and official validBlocks relation,
    // including distinct trapped chest and the sign/spawner naming mismatch.
    for (block, expected_type) in [
        ("minecraft:chest", "minecraft:chest"),
        ("minecraft:trapped_chest", "minecraft:trapped_chest"),
        ("minecraft:furnace", "minecraft:furnace"),
        ("minecraft:hopper", "minecraft:hopper"),
        ("minecraft:barrel", "minecraft:barrel"),
        ("minecraft:shulker_box", "minecraft:shulker_box"),
        ("minecraft:white_banner", "minecraft:banner"),
        ("minecraft:oak_sign", "minecraft:sign"),
        ("minecraft:campfire", "minecraft:campfire"),
        ("minecraft:lectern", "minecraft:lectern"),
        ("minecraft:spawner", "minecraft:mob_spawner"),
    ] {
        let state = official
            .block_state_by_name(block)
            .expect("real official BE block state");
        let id = official
            .block_entity_type_for_state(state)
            .expect("canonical BE block has registered type");
        assert!(official.block_requires_block_entity(state), "{block}");
        assert_eq!(
            official.block_entity_type_name(id),
            Some(expected_type),
            "{block}"
        );
    }
    for block in [
        "minecraft:air",
        "minecraft:stone",
        "minecraft:dirt",
        "minecraft:oak_log",
        "minecraft:lantern",
    ] {
        let state = official
            .block_state_by_name(block)
            .expect("real official non-BE block state");
        assert!(!official.block_requires_block_entity(state), "{block}");
        assert_eq!(official.block_entity_type_for_state(state), None, "{block}");
    }

    // Migration parity, not an independent official-data extraction claim:
    // enumerate every valid state and compare the actual old owner lookup.
    // Positive count and type coverage guard against a vacuous all-None match.
    assert_eq!(official.state_count(), 35_723);
    let mut mapped = 0;
    let mut covered = BTreeSet::new();
    for id in 0..35_723_u32 {
        let state = BlockStateId(id);
        assert!(
            official.block_state_properties(state).is_some(),
            "valid official state {id}"
        );
        let old = arrow_world::mutable::block_entity_type_for_state(id);
        let new = official.block_entity_type_for_state(state);
        assert_eq!(new, old, "MC 26.3 state {id}");
        assert_eq!(
            official.block_requires_block_entity(state),
            old.is_some(),
            "MC 26.3 state {id}"
        );
        if let Some(type_id) = old {
            mapped += 1;
            covered.insert(type_id);
        }
    }
    assert_eq!(mapped, 4_743);
    assert_eq!(covered, (0..49).collect::<BTreeSet<_>>());
    assert_eq!(
        official.block_entity_type_for_state(BlockStateId(35_723)),
        None
    );
    assert!(!official.block_requires_block_entity(BlockStateId(u32::MAX)));
}
