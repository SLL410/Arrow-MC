//! Independent public contracts for the merged Batch 15 official data,
//! container proposal adapters, and generation-fenced menu packet builders.
//! Actual owner views and protocol frames only; a proposal is not a commit.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};

use arrow_engine::{
    features::{
        container::{
            ContainerFeatureError, ContainerFence, FurnaceClick, FurnaceRecipeTable, HopperFacing,
            HopperOrientation, NamedCompletion, NamedFuel, NamedRecipe, NamedStack,
            OfficialFurnaceRules, SlotPreimage, StoredContainer, discover_chest,
            plan_furnace_click, plan_furnace_update, plan_hopper_pull, plan_hopper_push,
            read_hopper_orientation,
        },
        inventory::menu::{
            ContainerMenuKind, ContainerMenuTracker, MenuError, MenuSlots, build_container_close,
            build_container_set_content, build_container_set_slot, build_furnace_data_packets,
            build_open_screen, within_reach,
        },
    },
    official::OfficialData,
    state::{
        entity::EntityStore,
        player::{PlayerRecord, PlayerStore},
        world::{
            BlockEntityData, Chunk, ChunkSection, SECTION_COUNT, SECTION_VOLUME, SpatialCellGrid,
            WorldState,
        },
    },
};
use arrow_game::{
    container::{
        ChestSlot, ContainerTarget, FurnaceClickSlot, FurnaceTickDelta, FurnaceTickState, SlotWrite,
    },
    item::{InventoryBox, InventoryRead, ItemComponents, ItemStack, SlotBox, SlotIndex},
    types::{
        BlockEntityGen, BlockId, BlockPos, BlockRead, ConnGen, EntityId, ItemId, PlayerId,
        Rotation, Vec3d,
    },
};
use arrow_protocol::{
    ClientboundPacket, NbtTag, PacketFramer, PacketReader,
    generated::registries::menu,
    packets::inventory::{
        ContainerCloseS2C, ContainerSetContent, ContainerSetData, ContainerSetSlot,
        ItemStack as WireStack, NetworkNbt, OpenScreen,
    },
};
use arrow_world::nbt::TypedNbtCompound;
use bytes::BytesMut;
use uuid::Uuid;

#[test]
fn t2_official_26_3_friction_73_smelting_and_347_cooking_fuels() {
    let generated = std::env::var_os("ARROW_OFFICIAL_GENERATED").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated"),
        PathBuf::from,
    );
    let data = OfficialData::load(generated).expect("pinned 26.3 data and registry capture");
    // Official Java float constants are promoted to f64 by the public API.
    for (name, value) in [
        ("minecraft:ice", 0.98_f32),
        ("minecraft:packed_ice", 0.98_f32),
        ("minecraft:frosted_ice", 0.98_f32),
        ("minecraft:slime_block", 0.8_f32),
        ("minecraft:blue_ice", 0.989_f32),
        ("minecraft:stone", 0.6_f32),
    ] {
        let block = data.block_by_name(name).expect("real official block");
        assert_eq!(
            data.block_slipperiness(block),
            Some(f64::from(value)),
            "{name}"
        );
    }
    let non_default = (0..u32::try_from(data.block_count()).unwrap())
        .map(BlockId)
        .filter(|&id| data.block_slipperiness(id).expect("known block") != f64::from(0.6_f32))
        .map(|id| data.block_name(id).unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        non_default,
        BTreeSet::from([
            "minecraft:ice",
            "minecraft:packed_ice",
            "minecraft:frosted_ice",
            "minecraft:slime_block",
            "minecraft:blue_ice"
        ])
    );
    assert_eq!(data.block_slipperiness(BlockId(u32::MAX)), None);

    let item = |name: &str| data.item_by_name(name).expect("real official item");
    assert_eq!(data.smelting_recipes().len(), 73);
    let iron = data
        .smelting_recipe_for(item("minecraft:iron_ore"))
        .expect("iron ore recipe");
    assert!(iron.inputs.contains(&item("minecraft:iron_ore")));
    assert_eq!(
        (iron.result, iron.result_count, iron.cooking_ticks),
        (item("minecraft:iron_ingot"), 1, 200)
    );
    let cobble = data
        .smelting_recipe_for(item("minecraft:cobblestone"))
        .expect("cobble recipe");
    assert_eq!(
        (cobble.result, cobble.result_count, cobble.cooking_ticks),
        (item("minecraft:stone"), 1, 200)
    );
    assert!(data.smelting_recipe_for(item("minecraft:dirt")).is_none());
    assert!(data.smelting_recipe_for(ItemId(u32::MAX)).is_none());

    // Count observed registry entries, not a constant returned by a fixture.
    let fuel_count = (0..u32::try_from(data.item_count()).unwrap())
        .map(ItemId)
        .filter(|&id| data.cooking_fuel(id).is_some())
        .count();
    assert_eq!(fuel_count, 347);
    let coal = data.cooking_fuel(item("minecraft:coal")).expect("coal");
    assert_eq!(coal.burn_ticks_normal, 1600);
    assert_eq!(coal.crafting_remainder, None);
    let lava = data
        .cooking_fuel(item("minecraft:lava_bucket"))
        .expect("lava bucket");
    assert_eq!(lava.burn_ticks_normal, 20000);
    assert_eq!(lava.crafting_remainder, Some(item("minecraft:bucket")));
    assert!(data.cooking_fuel(item("minecraft:stone")).is_none());
    assert!(data.is_known_non_fuel(item("minecraft:stone")));
    assert!(!data.is_known_non_fuel(item("minecraft:coal")));
    assert!(data.cooking_fuel(ItemId(u32::MAX)).is_none());
    assert!(!data.is_known_non_fuel(ItemId(u32::MAX)));
}

#[test]
fn t2_container_adapters_chest_furnace_hopper_end_to_end() {
    let generated = std::env::var_os("ARROW_OFFICIAL_GENERATED").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated"),
        PathBuf::from,
    );
    let data = OfficialData::load(generated).expect("pinned official data");
    let item = |name: &str| data.item_by_name(name).unwrap();
    let stone = |count| ItemStack::new(item("minecraft:stone"), count);
    let ore = |count| ItemStack::new(item("minecraft:iron_ore"), count);
    let coal = |count| ItemStack::new(item("minecraft:coal"), count);
    let iron = |count| ItemStack::new(item("minecraft:iron_ingot"), count);

    let single = BlockPos::new(1, 64, 1);
    let left = BlockPos::new(3, 64, 1);
    let right = BlockPos::new(4, 64, 1);
    let furnace = BlockPos::new(6, 64, 1);
    let hopper = BlockPos::new(8, 64, 1);
    let east = BlockPos::new(9, 64, 1);
    let above = BlockPos::new(8, 65, 1);
    let missing_hopper = BlockPos::new(10, 64, 1);
    let missing = BlockPos::new(11, 64, 1);
    let wrong_hopper = BlockPos::new(12, 64, 1);
    let wrong = BlockPos::new(13, 64, 1);
    let unsupported_hopper = BlockPos::new(14, 64, 1);
    let unsupported = BlockPos::new(15, 64, 1);
    let ordinary = BlockPos::new(1, 64, 2);

    let air = data.block_state_by_name("minecraft:air").unwrap();
    let local = single.local_pos().unwrap();
    let section_index = local.section_index().unwrap();
    let mut dense = Box::new([air; SECTION_VOLUME]);
    let mut block_entities = BTreeMap::new();
    let mut generation = 1;
    {
        // Seed genuine chunk sections and actual BlockEntityData / SlotBox
        // owners. Absent and capacity-mismatched records are intentional
        // negative preimages; nothing invents a record in a lookup.
        let mut place = |pos: BlockPos,
                         name: &str,
                         capacity: Option<usize>,
                         contents: &[(usize, ItemStack)]| {
            let state = data
                .block_state_by_name(name)
                .expect("official state/properties");
            let local = pos.local_pos().unwrap();
            assert_eq!(local.section_index(), Some(section_index));
            dense[local.section_block_index().unwrap()] = state;
            if let Some(capacity) = capacity {
                let kind = data
                    .block_entity_type_for_state(state)
                    .and_then(|id| data.block_entity_type_name(id))
                    .expect("official storage kind");
                let mut slots = SlotBox::new(capacity).unwrap();
                for (index, stack) in contents {
                    assert!(slots.set_slot(*index, Some(stack.clone())).unwrap());
                }
                let record = BlockEntityData::with_container(
                    kind.to_owned(),
                    BlockEntityGen(generation),
                    TypedNbtCompound::new(),
                    slots,
                );
                generation += 1;
                assert!(block_entities.insert(local, record).is_none());
            }
        };
        place(
            single,
            "minecraft:chest[facing=north,type=single]",
            Some(27),
            &[(0, stone(3))],
        );
        place(
            left,
            "minecraft:chest[facing=north,type=left]",
            Some(27),
            &[(0, stone(2))],
        );
        place(
            right,
            "minecraft:chest[facing=north,type=right]",
            Some(27),
            &[(0, stone(60))],
        );
        place(
            furnace,
            "minecraft:furnace",
            Some(3),
            &[(0, ore(2)), (1, coal(2))],
        );
        place(
            hopper,
            "minecraft:hopper[facing=east,enabled=true]",
            Some(5),
            &[(0, stone(2))],
        );
        place(
            east,
            "minecraft:chest[facing=north,type=single]",
            Some(27),
            &[(0, stone(5))],
        );
        place(
            above,
            "minecraft:chest[facing=north,type=single]",
            Some(27),
            &[(0, stone(4))],
        );
        place(
            missing_hopper,
            "minecraft:hopper[facing=east,enabled=true]",
            Some(5),
            &[(0, stone(1))],
        );
        place(
            missing,
            "minecraft:chest[facing=north,type=single]",
            None,
            &[],
        );
        place(
            wrong_hopper,
            "minecraft:hopper[facing=east,enabled=true]",
            Some(5),
            &[(0, stone(1))],
        );
        place(
            wrong,
            "minecraft:chest[facing=north,type=single]",
            Some(5),
            &[],
        );
        place(
            unsupported_hopper,
            "minecraft:hopper[facing=east,enabled=true]",
            Some(5),
            &[(0, stone(1))],
        );
        place(unsupported, "minecraft:brewing_stand", None, &[]);
        place(ordinary, "minecraft:stone", None, &[]);
    }
    let shared_air = Arc::new(ChunkSection::filled(air));
    let mut sections = vec![shared_air; SECTION_COUNT];
    sections[section_index] = Arc::new(ChunkSection::from_blocks(dense));
    let mut world = WorldState::new(4);
    world
        .insert_chunk(
            single.chunk_pos(),
            Chunk::new(sections.into_boxed_slice(), block_entities).unwrap(),
        )
        .unwrap();
    world.finish_startup_restore();

    let lookup = |read: &WorldState, pos: BlockPos| {
        // The supplied immutable view must be the actual seeded owner.
        assert!(std::ptr::eq(read, &world));
        let record = world.block_entity(pos)?;
        Some(StoredContainer {
            pos,
            kind: &record.kind,
            generation: record.r#gen,
            container_rev: record.container_rev(),
            slots: record.container()?,
        })
    };
    let fence = |pos: BlockPos| {
        let record = world.block_entity(pos).unwrap();
        ContainerFence {
            pos,
            state: world.block_state(pos).unwrap(),
            generation: record.r#gen,
            container_rev: record.container_rev(),
            slot_box_revision: record.container().unwrap().revision(),
        }
    };

    let mut player = InventoryBox::new();
    assert!(player.set_slot(SlotIndex(0), Some(stone(10))).unwrap());
    assert!(player.set_slot(SlotIndex(1), Some(coal(2))).unwrap());
    let player_before = player.snapshot_slots();
    let player_rev = player.revision();
    let world_rev = world.revision();

    let chest = discover_chest(&world, &data, single, &lookup).unwrap();
    assert_eq!(chest.primary_pos(), single);
    assert_eq!(chest.secondary_pos(), None);
    assert_eq!(chest.view().unwrap().capacity(), 27);
    let click = chest
        .plan_slot_click(&player, ChestSlot::Chest(0), ChestSlot::Player(0), 2, &data)
        .unwrap();
    assert_eq!(click.block_fences, [fence(single)]);
    assert_eq!(
        click.plan.expected_revisions,
        [
            (ContainerTarget::PlayerMain, player_rev.0),
            (
                ContainerTarget::Container(single),
                fence(single).container_rev
            ),
        ]
    );
    assert_eq!(
        click.plan.writes,
        [
            SlotWrite {
                container_id: ContainerTarget::PlayerMain,
                slot_index: 0,
                new_stack: Some(stone(12))
            },
            SlotWrite {
                container_id: ContainerTarget::Container(single),
                slot_index: 0,
                new_stack: Some(stone(1))
            },
        ]
    );
    assert_eq!(
        click.slot_preimages,
        [
            SlotPreimage {
                target: ContainerTarget::PlayerMain,
                index: 0,
                stack: Some(stone(10))
            },
            SlotPreimage {
                target: ContainerTarget::Container(single),
                index: 0,
                stack: Some(stone(3))
            },
        ]
    );

    let double = discover_chest(&world, &data, left, &lookup).unwrap();
    assert_eq!(
        (double.primary_pos(), double.secondary_pos()),
        (right, Some(left))
    );
    assert_eq!(double.view().unwrap().capacity(), 54);
    let reverse = discover_chest(&world, &data, right, &lookup).unwrap();
    assert_eq!(
        (reverse.primary_pos(), reverse.secondary_pos()),
        (right, Some(left))
    );
    let shift = double
        .plan_shift_click(&player, ChestSlot::Player(0), &data)
        .unwrap();
    assert_eq!(shift.block_fences, [fence(right), fence(left)]);
    assert_eq!(
        shift.plan.writes,
        [
            SlotWrite {
                container_id: ContainerTarget::Container(right),
                slot_index: 0,
                new_stack: Some(stone(64))
            },
            SlotWrite {
                container_id: ContainerTarget::Container(left),
                slot_index: 0,
                new_stack: Some(stone(8))
            },
            SlotWrite {
                container_id: ContainerTarget::PlayerMain,
                slot_index: 0,
                new_stack: None
            },
        ]
    );
    assert_eq!(
        shift.slot_preimages,
        [
            SlotPreimage {
                target: ContainerTarget::Container(right),
                index: 0,
                stack: Some(stone(60))
            },
            SlotPreimage {
                target: ContainerTarget::Container(left),
                index: 0,
                stack: Some(stone(2))
            },
            SlotPreimage {
                target: ContainerTarget::PlayerMain,
                index: 0,
                stack: Some(stone(10))
            },
        ]
    );
    assert_eq!(
        shift.plan.expected_revisions,
        [
            (ContainerTarget::PlayerMain, player_rev.0),
            (
                ContainerTarget::Container(right),
                fence(right).container_rev
            ),
            (ContainerTarget::Container(left), fence(left).container_rev),
        ]
    );
    assert!(matches!(discover_chest(&world, &data, missing, &lookup),
        Err(ContainerFeatureError::InvalidStorage(pos)) if pos == missing));
    assert!(matches!(discover_chest(&world, &data, wrong, &lookup),
        Err(ContainerFeatureError::InvalidStorage(pos)) if pos == wrong));
    assert!(matches!(discover_chest(&world, &data, ordinary, &lookup),
        Err(ContainerFeatureError::UnsupportedContainer(pos)) if pos == ordinary));

    // Populate the actual adapter's narrow resolved fact table from the
    // actual pinned OfficialData, not a hardcoded recipe/fuel resolver.
    // Ordinary iron ore does not have the wet-sponge bucket side effect.
    let recipe = data
        .smelting_recipe_for(item("minecraft:iron_ore"))
        .unwrap();
    let fuel = data.cooking_fuel(item("minecraft:coal")).unwrap();
    let prototype =
        &data.item_components(item("minecraft:coal")).unwrap()["minecraft:cooking_fuel"];
    assert!(fuel.crafting_remainder.is_none());
    let mut table = FurnaceRecipeTable::new(&data);
    table
        .insert_recipe(
            "minecraft:iron_ore",
            Some(NamedRecipe {
                result: NamedStack {
                    item: data.item_name(recipe.result).unwrap(),
                    count: recipe.result_count,
                    components: ItemComponents::default(),
                },
                cook_ticks: recipe.cooking_ticks,
                completion: NamedCompletion::Unchanged,
            }),
        )
        .unwrap();
    table
        .insert_fuel(
            "minecraft:coal",
            Some(NamedFuel {
                burn_time_provider: prototype["burn_time"].as_str().unwrap(),
                speed_multiplier_provider: prototype["speed_multiplier"].as_str().unwrap(),
                burn_ticks: fuel.burn_ticks_normal,
                speed_multiplier: fuel.speed_multiplier_normal,
                remainder: None,
            }),
        )
        .unwrap();
    let rules = OfficialFurnaceRules::new(&table);
    let click = plan_furnace_click(
        &world,
        furnace,
        &lookup,
        &player,
        FurnaceClick {
            source: FurnaceClickSlot::Player(1),
            destination: FurnaceClickSlot::Furnace(1),
            count: 1,
        },
        &rules,
    )
    .unwrap();
    assert_eq!(click.block_fences, [fence(furnace)]);
    assert_eq!(
        click.plan.writes,
        [
            SlotWrite {
                container_id: ContainerTarget::Container(furnace),
                slot_index: 1,
                new_stack: Some(coal(3))
            },
            SlotWrite {
                container_id: ContainerTarget::PlayerMain,
                slot_index: 1,
                new_stack: Some(coal(1))
            },
        ]
    );
    assert_eq!(
        click.slot_preimages,
        [
            SlotPreimage {
                target: ContainerTarget::Container(furnace),
                index: 1,
                stack: Some(coal(2))
            },
            SlotPreimage {
                target: ContainerTarget::PlayerMain,
                index: 1,
                stack: Some(coal(2))
            },
        ]
    );
    let cold = FurnaceTickState {
        timers: FurnaceTickDelta::default(),
        cook_total: recipe.cooking_ticks,
        speed_multiplier: fuel.speed_multiplier_normal,
    };
    let ignition = plan_furnace_update(&world, furnace, &lookup, cold, &rules).unwrap();
    assert_eq!(ignition.block_fences, [fence(furnace)]);
    assert_eq!(
        ignition.plan.delta,
        FurnaceTickDelta {
            burn_ticks_left: 1600,
            cook_progress: 1,
            fuel_total: 1600
        }
    );
    assert_eq!(
        ignition.plan.transfer.writes,
        [SlotWrite {
            container_id: ContainerTarget::Container(furnace),
            slot_index: 1,
            new_stack: Some(coal(1))
        },]
    );
    assert_eq!(
        ignition.slot_preimages,
        [SlotPreimage {
            target: ContainerTarget::Container(furnace),
            index: 1,
            stack: Some(coal(2))
        },]
    );
    let finishing = FurnaceTickState {
        timers: FurnaceTickDelta {
            burn_ticks_left: 2,
            fuel_total: fuel.burn_ticks_normal,
            cook_progress: recipe.cooking_ticks - 1,
        },
        ..cold
    };
    let smelt = plan_furnace_update(&world, furnace, &lookup, finishing, &rules).unwrap();
    assert_eq!(smelt.block_fences, [fence(furnace)]);
    assert_eq!(smelt.plan.delta.cook_progress, 0);
    assert_eq!(
        smelt.plan.transfer.writes,
        [
            SlotWrite {
                container_id: ContainerTarget::Container(furnace),
                slot_index: 0,
                new_stack: Some(ore(1))
            },
            SlotWrite {
                container_id: ContainerTarget::Container(furnace),
                slot_index: 2,
                new_stack: Some(iron(1))
            },
        ]
    );
    assert_eq!(
        smelt.slot_preimages,
        [
            SlotPreimage {
                target: ContainerTarget::Container(furnace),
                index: 0,
                stack: Some(ore(2))
            },
            SlotPreimage {
                target: ContainerTarget::Container(furnace),
                index: 2,
                stack: None
            },
        ]
    );

    let orientation = read_hopper_orientation(&world, &data, hopper).unwrap();
    assert_eq!(
        orientation,
        HopperOrientation {
            facing: HopperFacing::East,
            enabled: true
        }
    );
    assert_eq!(orientation.push_target(hopper), Some(east));
    assert_eq!(HopperOrientation::pull_target(hopper), Some(above));
    let push = plan_hopper_push(&world, hopper, &lookup, 0, &rules)
        .unwrap()
        .unwrap();
    assert_eq!(push.block_fences, [fence(hopper), fence(east)]);
    assert_eq!(push.plan.new_cooldown_ticks, 8);
    assert_eq!(
        push.plan.transfer.writes,
        [
            SlotWrite {
                container_id: ContainerTarget::Container(east),
                slot_index: 0,
                new_stack: Some(stone(6))
            },
            SlotWrite {
                container_id: ContainerTarget::Container(hopper),
                slot_index: 0,
                new_stack: Some(stone(1))
            },
        ]
    );
    assert_eq!(
        push.slot_preimages,
        [
            SlotPreimage {
                target: ContainerTarget::Container(east),
                index: 0,
                stack: Some(stone(5))
            },
            SlotPreimage {
                target: ContainerTarget::Container(hopper),
                index: 0,
                stack: Some(stone(2))
            },
        ]
    );
    let pull = plan_hopper_pull(&world, hopper, &lookup, 0, &rules)
        .unwrap()
        .unwrap();
    assert_eq!(pull.block_fences, [fence(hopper), fence(above)]);
    assert_eq!(pull.plan.new_cooldown_ticks, 8);
    assert_eq!(
        pull.plan.transfer.writes,
        [
            SlotWrite {
                container_id: ContainerTarget::Container(hopper),
                slot_index: 0,
                new_stack: Some(stone(3))
            },
            SlotWrite {
                container_id: ContainerTarget::Container(above),
                slot_index: 0,
                new_stack: Some(stone(3))
            },
        ]
    );
    assert_eq!(
        pull.slot_preimages,
        [
            SlotPreimage {
                target: ContainerTarget::Container(hopper),
                index: 0,
                stack: Some(stone(2))
            },
            SlotPreimage {
                target: ContainerTarget::Container(above),
                index: 0,
                stack: Some(stone(4))
            },
        ]
    );
    assert!(
        matches!(plan_hopper_push(&world, missing_hopper, &lookup, 0, &rules),
        Err(ContainerFeatureError::InvalidStorage(pos)) if pos == missing)
    );
    assert!(
        matches!(plan_hopper_push(&world, wrong_hopper, &lookup, 0, &rules),
        Err(ContainerFeatureError::InvalidStorage(pos)) if pos == wrong)
    );
    assert!(
        matches!(plan_hopper_push(&world, unsupported_hopper, &lookup, 0, &rules),
        Err(ContainerFeatureError::UnsupportedContainer(pos)) if pos == unsupported)
    );

    // All proposals were read-only; a real commit is a separate owner action.
    assert_eq!(world.revision(), world_rev);
    assert_eq!(player.snapshot_slots(), player_before);
    assert_eq!(player.revision(), player_rev);
    for (pos, expected) in [
        (single, stone(3)),
        (left, stone(2)),
        (right, stone(60)),
        (furnace, ore(2)),
        (hopper, stone(2)),
        (east, stone(5)),
        (above, stone(4)),
    ] {
        let record = world.block_entity(pos).unwrap();
        assert_eq!(record.container().unwrap().slot(0), Some(&expected));
        assert_eq!(record.container_rev(), 0);
    }
}

#[test]
fn t2_container_menu_session_reach_and_official_25_menu_registry() {
    let generated = std::env::var_os("ARROW_OFFICIAL_GENERATED").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated"),
        PathBuf::from,
    );
    let data = OfficialData::load(&generated).expect("official pinned registry");
    // Compare the compiled registry with the actual report verified by
    // OfficialData::load, not just the registry's self-consistent lookups.
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(generated.join("reports/registries.json")).unwrap())
            .unwrap();
    let reported = report["minecraft:menu"]["entries"].as_object().unwrap();
    assert_eq!(reported.len(), 25);
    assert_eq!(menu::ALL.len(), reported.len());
    let mut ids = BTreeSet::new();
    for &(name, id) in menu::ALL {
        assert!(ids.insert(id));
        assert_eq!(reported[name]["protocol_id"].as_i64(), Some(i64::from(id)));
        assert_eq!(menu::by_name(name), Some(id));
        assert_eq!(menu::by_id(id), Some(name));
    }
    assert_eq!(ids, (0..25).collect::<BTreeSet<_>>());
    for name in [
        "minecraft:generic_9x3",
        "minecraft:generic_9x6",
        "minecraft:furnace",
        "minecraft:hopper",
    ] {
        let id = menu::by_name(name).expect("official menu type");
        assert_eq!(menu::by_id(id), Some(name));
    }
    assert_eq!(menu::by_name("minecraft:missing_menu"), None);
    assert_eq!(menu::by_id(25), None);

    let primary = BlockPos::new(2, 64, 2);
    let secondary = BlockPos::new(3, 64, 2);
    let far = BlockPos::new(20, 64, 2);
    let position = Vec3d::new(2.5, 64.5, 2.5);
    assert!(within_reach(position, primary, Some(secondary)));
    assert!(within_reach(position, primary, None));
    assert!(!within_reach(position, far, None));
    assert!(!within_reach(position, primary, Some(far)));

    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    let mut spatial = SpatialCellGrid::new();
    let player = PlayerId(1);
    let generation = ConnGen(7);
    let record = PlayerRecord::new(
        Uuid::from_u128(1),
        "MenuTester".to_owned(),
        entities.alloc_entity_id().unwrap(),
        position,
        Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
        generation,
    )
    .unwrap();
    players.admit(player, record, &mut spatial).unwrap();
    let mut tracker = ContainerMenuTracker::new();
    assert!(matches!(
        tracker.open(
            &players,
            player,
            ConnGen(6),
            primary,
            None,
            ContainerMenuKind::Chest27
        ),
        Err(MenuError::StaleConnection)
    ));
    assert!(matches!(
        tracker.open(
            &players,
            player,
            generation,
            far,
            None,
            ContainerMenuKind::Chest27
        ),
        Err(MenuError::OutOfReach)
    ));
    assert!(matches!(
        tracker.open(
            &players,
            player,
            generation,
            primary,
            None,
            ContainerMenuKind::DoubleChest54
        ),
        Err(MenuError::InvalidLayout)
    ));

    let opened = tracker
        .open(
            &players,
            player,
            generation,
            primary,
            Some(secondary),
            ContainerMenuKind::DoubleChest54,
        )
        .unwrap();
    assert_eq!(tracker.active(player, generation), Some(&opened));
    assert_eq!(
        tracker.viewers_of(primary),
        [(player, generation, opened.window_id)]
    );
    assert_eq!(
        tracker.viewers_of(secondary),
        [(player, generation, opened.window_id)]
    );
    assert!(tracker.viewers_of(far).is_empty());
    let updated = tracker
        .bump_state(
            &players,
            player,
            generation,
            opened.window_id,
            opened.menu_state_id,
        )
        .unwrap();
    assert_eq!(updated.menu_state_id, (opened.menu_state_id + 1) & 0x7fff);
    assert_eq!(tracker.active(player, generation), Some(&updated));
    assert!(matches!(
        tracker.bump_state(
            &players,
            player,
            generation,
            opened.window_id,
            opened.menu_state_id
        ),
        Err(MenuError::StaleMenu)
    ));

    let item = data.item_by_name("minecraft:stone").unwrap();
    let item_second = data.item_by_name("minecraft:coal").unwrap();
    let mut slots_primary = SlotBox::new(27).unwrap();
    let mut slots_secondary = SlotBox::new(27).unwrap();
    slots_primary
        .set_slot(0, Some(ItemStack::new(item, 5)))
        .unwrap();
    slots_secondary
        .set_slot(0, Some(ItemStack::new(item_second, 3)))
        .unwrap();
    let owner = players.get(player).unwrap();
    let slots = MenuSlots {
        primary: &slots_primary,
        secondary: Some(&slots_secondary),
        player: owner.inventory(),
    };
    let title = NetworkNbt::from_nbt_tag(&NbtTag::String("Double chest".to_owned())).unwrap();
    let screen = build_open_screen(&updated, title, menu::by_name).unwrap();
    assert_eq!(
        screen.menu_type,
        menu::by_name("minecraft:generic_9x6").unwrap()
    );
    assert_eq!(screen.container_id, i32::from(updated.window_id));
    assert_eq!(
        screen.title.to_nbt_tag().unwrap(),
        NbtTag::String("Double chest".to_owned())
    );
    let content = build_container_set_content(&updated, slots, owner.cursor_item(), &data).unwrap();
    assert_eq!(
        (content.container_id, content.state_id, content.items.len()),
        (i32::from(updated.window_id), updated.menu_state_id, 90)
    );
    assert!(
        matches!(&content.items[0], WireStack::Present { count: 5, item_id, .. }
        if *item_id == i32::try_from(item.0).unwrap())
    );
    assert!(
        matches!(&content.items[27], WireStack::Present { count: 3, item_id, .. }
        if *item_id == i32::try_from(item_second.0).unwrap())
    );
    assert_eq!(content.carried_item, WireStack::Empty);
    let set_slot = build_container_set_slot(&updated, slots, 27, &data).unwrap();
    assert_eq!(
        (set_slot.container_id, set_slot.state_id, set_slot.slot),
        (content.container_id, content.state_id, 27)
    );
    assert_eq!(set_slot.item, content.items[27]);
    assert!(matches!(
        build_container_set_slot(&updated, slots, 90, &data),
        Err(MenuError::InvalidSlot)
    ));

    let mut framer = PacketFramer::new();
    framer.set_compression_threshold(Some(32));
    let mut wire = BytesMut::new();
    framer.encode_packet(&screen, &mut wire).unwrap();
    let packet = framer.try_decode_frame(&mut wire).unwrap().unwrap();
    assert_eq!(packet.id, OpenScreen::PACKET_ID);
    let mut reader = PacketReader::new(packet.payload.as_ref());
    assert_eq!(OpenScreen::decode_body(&mut reader).unwrap(), screen);
    assert!(reader.is_empty() && wire.is_empty());

    framer.encode_packet(&content, &mut wire).unwrap();
    let packet = framer.try_decode_frame(&mut wire).unwrap().unwrap();
    assert_eq!(packet.id, ContainerSetContent::PACKET_ID);
    let mut reader = PacketReader::new(packet.payload.as_ref());
    assert_eq!(
        ContainerSetContent::decode_body(&mut reader).unwrap(),
        content
    );
    assert!(reader.is_empty() && wire.is_empty());

    framer.encode_packet(&set_slot, &mut wire).unwrap();
    let packet = framer.try_decode_frame(&mut wire).unwrap().unwrap();
    assert_eq!(packet.id, ContainerSetSlot::PACKET_ID);
    let mut reader = PacketReader::new(packet.payload.as_ref());
    assert_eq!(
        ContainerSetSlot::decode_body(&mut reader).unwrap(),
        set_slot
    );
    assert!(reader.is_empty() && wire.is_empty());

    let closed = tracker
        .close(&players, player, generation, updated.window_id)
        .unwrap();
    assert_eq!(closed, updated);
    assert!(tracker.active(player, generation).is_none());
    assert!(tracker.viewers_of(primary).is_empty());

    let furnace_menu = tracker
        .open(
            &players,
            player,
            generation,
            primary,
            None,
            ContainerMenuKind::Furnace3,
        )
        .unwrap();
    assert_ne!(furnace_menu.window_id, updated.window_id);
    let timers = FurnaceTickState {
        timers: FurnaceTickDelta {
            burn_ticks_left: 1200,
            fuel_total: 1600,
            cook_progress: 42,
        },
        cook_total: 200,
        speed_multiplier: 1.0,
    };
    let packets = build_furnace_data_packets(&furnace_menu, &timers).unwrap();
    for (index, data_packet) in packets.into_iter().enumerate() {
        assert_eq!(data_packet.container_id, i32::from(furnace_menu.window_id));
        assert_eq!(
            (data_packet.property, data_packet.value),
            (i16::try_from(index).unwrap(), [1200, 1600, 42, 200][index])
        );
        framer.encode_packet(&data_packet, &mut wire).unwrap();
        let packet = framer.try_decode_frame(&mut wire).unwrap().unwrap();
        assert_eq!(packet.id, ContainerSetData::PACKET_ID);
        let mut reader = PacketReader::new(packet.payload.as_ref());
        assert_eq!(
            ContainerSetData::decode_body(&mut reader).unwrap(),
            data_packet
        );
        assert!(reader.is_empty() && wire.is_empty());
    }

    let close = build_container_close(&furnace_menu).unwrap();
    assert_eq!(close.container_id, i32::from(furnace_menu.window_id));
    framer.encode_packet(&close, &mut wire).unwrap();
    let packet = framer.try_decode_frame(&mut wire).unwrap().unwrap();
    assert_eq!(packet.id, ContainerCloseS2C::PACKET_ID);
    let mut reader = PacketReader::new(packet.payload.as_ref());
    assert_eq!(ContainerCloseS2C::decode_body(&mut reader).unwrap(), close);
    assert!(reader.is_empty() && wire.is_empty());

    assert_eq!(
        tracker
            .close(&players, player, generation, furnace_menu.window_id)
            .unwrap(),
        furnace_menu
    );
    let hopper_menu = tracker
        .open(
            &players,
            player,
            generation,
            primary,
            None,
            ContainerMenuKind::Hopper5,
        )
        .unwrap();
    assert_eq!(
        tracker.viewers_of(primary),
        [(player, generation, hopper_menu.window_id)]
    );
    players.remove(player, generation, &mut spatial).unwrap();
    tracker.prune_disconnected(&players);
    assert!(tracker.active(player, generation).is_none());
    assert!(tracker.viewers_of(primary).is_empty());
}
