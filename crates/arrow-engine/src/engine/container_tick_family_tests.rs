//! Blast furnace, smoker and barrel ticks through the real scheduler.
use super::*;
use crate::{
    engine::delivery::container::resolve_binding,
    features::{
        container::{
            OfficialDataFurnaceRules, official_menu_type_id, plan_hopper_push_tx,
            read_furnace_timers,
        },
        inventory::menu::ContainerMenuKind,
    },
    persist::{
        ArwChunkDeltaRecord, CoupledSaveOp, PERSIST_SCHEMA_VERSION, PersistCommand, PersistEvent,
        PersistHandle, PersistKey, PersistedBlockEntity, WorldStorageKey,
        region_store::ArwV2RegionStore,
    },
    state::{
        player::PlayerStore,
        shared::SharedStore,
        world::{
            BlockEntityData, Chunk, ChunkSection, SECTION_COUNT, SECTION_VOLUME,
            WorldIncarnationAllocator,
        },
    },
};
use arrow_game::{
    container::FurnaceRuleResolver,
    item::SlotBox,
    types::{EntityId, SaveGen},
};
use arrow_world::{
    arw::{
        v2::{
            ArwV2ArchiveInput, ArwV2ChunkInput, BucketGrid, CompactSection, GlobalPalettes,
            ZlibCompressor,
        },
        wal::{RegionCoord, StdDirectorySync, WalSchemaBinding},
    },
    nbt::TypedNbtCompound,
    types::{BIOME_SECTION_VOLUME, DATA_VERSION_26_3, MIN_SECTION_Y},
};
use std::{
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[cfg(test)]
const MACHINES: [(&str, &str, &str, ContainerMenuKind, i32); 4] = [
    (
        "minecraft:furnace",
        "minecraft:raw_iron",
        "minecraft:iron_ingot",
        ContainerMenuKind::Furnace3,
        14,
    ),
    (
        "minecraft:blast_furnace",
        "minecraft:raw_iron",
        "minecraft:iron_ingot",
        ContainerMenuKind::BlastFurnace3,
        10,
    ),
    (
        "minecraft:smoker",
        "minecraft:potato",
        "minecraft:baked_potato",
        ContainerMenuKind::Smoker3,
        22,
    ),
    (
        "minecraft:barrel",
        "minecraft:dirt",
        "minecraft:dirt",
        ContainerMenuKind::Barrel27,
        2,
    ),
];

#[cfg(test)]
fn machine(index: usize) -> BlockPos {
    BlockPos::new(2 + 4 * index as i32, 68, 5)
}

#[cfg(test)]
fn input_source(index: usize) -> BlockPos {
    let pos = machine(index);
    if index == 3 {
        pos.offset(-1, 0, 0).unwrap()
    } else {
        pos.offset(0, 1, 0).unwrap()
    }
}

#[cfg(test)]
fn fixture(official: &OfficialData) -> (EngineState, Vec<BlockPos>) {
    let air = official.block_state_by_name("minecraft:air").unwrap();
    let section = machine(0).local_pos().unwrap().section_index().unwrap();
    let mut dense = Box::new([air; SECTION_VOLUME]);
    let mut records = BTreeMap::new();
    let mut positions = Vec::new();
    let mut generation = 1;
    for (i, &(name, input, _, menu, _)) in MACHINES.iter().enumerate() {
        let mut place = |pos: BlockPos, name: &str, capacity, item: Option<(&str, usize)>| {
            let state = official.block_state_by_name(name).unwrap();
            let local = pos.local_pos().unwrap();
            assert_eq!(local.section_index(), Some(section));
            dense[local.section_block_index().unwrap()] = state;
            let kind = official
                .block_entity_type_for_state(state)
                .and_then(|id| official.block_entity_type_name(id))
                .unwrap();
            let mut slots = SlotBox::new(capacity).unwrap();
            if let Some((item, slot)) = item {
                slots
                    .set_slot(
                        slot,
                        Some(ItemStack::new(
                            official.item_by_name(item).unwrap(),
                            if slot == 26 { 64 } else { 1 },
                        )),
                    )
                    .unwrap();
            }
            let record = BlockEntityData::with_container(
                kind.to_owned(),
                BlockEntityGen(generation),
                TypedNbtCompound::new(),
                slots,
            );
            generation += 1;
            assert!(records.insert(local, record).is_none());
            positions.push(pos);
        };
        let pos = machine(i);
        place(
            pos,
            name,
            menu.slot_count(),
            (i == 3).then_some(("minecraft:coal", 26)),
        );
        place(
            input_source(i),
            if i == 3 {
                "minecraft:hopper[facing=east,enabled=true]"
            } else {
                "minecraft:hopper[facing=down,enabled=true]"
            },
            5,
            Some((input, 0)),
        );
        place(
            pos.offset(0, -1, 0).unwrap(),
            "minecraft:hopper[facing=down,enabled=true]",
            5,
            None,
        );
        if i < 3 {
            place(
                pos.offset(-1, 0, 0).unwrap(),
                "minecraft:hopper[facing=east,enabled=true]",
                5,
                Some(("minecraft:coal", 0)),
            );
        } else {
            let above = pos.offset(0, 1, 0).unwrap().local_pos().unwrap();
            dense[above.section_block_index().unwrap()] =
                official.block_state_by_name("minecraft:stone").unwrap();
        }
    }
    let mut allocator = WorldIncarnationAllocator::new(NonZeroU64::new(1).unwrap());
    let mut world = allocator.create_world(4).unwrap();
    let air = Arc::new(ChunkSection::filled(air));
    let mut sections = vec![air; SECTION_COUNT];
    sections[section] = Arc::new(ChunkSection::from_blocks(dense));
    world
        .insert_chunk(
            machine(0).chunk_pos(),
            Chunk::new(sections.into_boxed_slice(), records).unwrap(),
        )
        .unwrap();
    world.finish_startup_restore();
    (
        EngineState {
            world,
            players: PlayerStore::new(),
            entities: EntityStore::new(EntityId(1)),
            shared: SharedStore::new(),
        },
        positions,
    )
}

#[cfg(test)]
fn push(
    state: &mut EngineState,
    dispatcher: &mut PostCommitDispatcher,
    official: &OfficialData,
    pos: BlockPos,
) {
    let plan = plan_hopper_push_tx(&state.world, official, pos)
        .unwrap()
        .unwrap();
    let mut hooks = EventFreeHooks::default();
    let outcome = {
        let mut executor = CommitExecutor::new_with_official(
            &mut state.world,
            &mut state.players,
            &mut state.entities,
            &mut state.shared,
            dispatcher,
            official,
        );
        FlowRunner::run(&mut executor, Ok(plan), &mut hooks)
    };
    assert!(matches!(outcome, FlowOutcome::Applied(_)));
    assert!(hooks.into_fault().is_none());
}

#[cfg(test)]
fn slot(state: &EngineState, pos: BlockPos, index: usize) -> Option<&ItemStack> {
    state
        .world
        .block_entity(pos)
        .unwrap()
        .container()
        .unwrap()
        .slot(index)
}

#[cfg(test)]
struct TempRoot(PathBuf);
#[cfg(test)]
impl Drop for TempRoot {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("family test temporary root cleanup: {error}");
        }
    }
}

#[cfg(test)]
fn save_and_reload(state: &EngineState, official: Arc<OfficialData>, positions: &[BlockPos]) {
    let root =
        TempRoot(std::env::temp_dir().join(format!("arrow-family-test-{}", uuid::Uuid::new_v4())));
    std::fs::create_dir(&root.0).unwrap();
    let world = WorldStorageKey::new("minecraft:overworld").unwrap();
    let chunk = machine(0).chunk_pos();
    let region = RegionCoord::from_chunk(chunk.x, chunk.z);
    let schema = WalSchemaBinding {
        data_version: DATA_VERSION_26_3 as u32,
        palette_hash: official.blocks_report_sha256(),
    };
    let store = Arc::new(
        ArwV2RegionStore::new(official, schema, Arc::new(ZlibCompressor::default())).unwrap(),
    );
    let empty = Arc::new(CompactSection::Uniform(0));
    let baseline = BTreeMap::from([(
        (world.clone(), region),
        ArwV2ArchiveInput {
            region,
            grid: BucketGrid::Grid4x4,
            data_version: DATA_VERSION_26_3 as u32,
            section_min_y: MIN_SECTION_Y as i16,
            section_count: SECTION_COUNT as u16,
            palettes: GlobalPalettes {
                blocks: vec!["minecraft:air".into()],
                biomes: vec!["minecraft:plains".into()],
            },
            chunks: vec![ArwV2ChunkInput {
                cx: chunk.x,
                cz: chunk.z,
                block_sections: vec![empty; SECTION_COUNT],
                biome_sections: vec![[0; BIOME_SECTION_VOLUME]; SECTION_COUNT],
                block_entities: Vec::new(),
                wire_cache: None,
            }],
        },
    )]);
    let open = || {
        PersistHandle::open_or_bootstrap_arw_v2(
            &root.0,
            4,
            schema,
            Arc::clone(&store),
            Arc::new(StdDirectorySync),
            baseline.clone(),
        )
        .unwrap()
    };
    let mut worker = open();
    let expected: BTreeMap<_, _> = positions
        .iter()
        .map(|&pos| {
            (
                pos.local_pos().unwrap(),
                state.world.block_entity(pos).unwrap().clone(),
            )
        })
        .collect();
    let barrel_above = machine(3).offset(0, 1, 0).unwrap();
    let blocks = positions
        .iter()
        .copied()
        .chain([barrel_above])
        .map(|pos| {
            (
                pos.local_pos().unwrap(),
                state.world.block_state(pos).unwrap(),
            )
        })
        .collect();
    let block_entities = expected
        .iter()
        .map(|(&pos, be)| (pos, Some(PersistedBlockEntity::from_live(be).unwrap())))
        .collect();
    worker
        .try_submit(PersistCommand::SaveCoupled {
            tx_id: 1,
            ops: vec![CoupledSaveOp::ArwChunk {
                world: world.clone(),
                record: ArwChunkDeltaRecord {
                    schema_version: PERSIST_SCHEMA_VERSION,
                    chunk,
                    save_gen: SaveGen(1),
                    blocks,
                    block_entities,
                },
            }],
        })
        .unwrap();
    let report = worker.shutdown_and_drain(Duration::from_secs(10)).unwrap();
    assert!(report.events.iter().any(|event| matches!(event, PersistEvent::CoupledSaved { tx_id: 1, generations }
        if generations.as_slice() == [(PersistKey::Chunk { world: world.clone(), chunk }, SaveGen(1))])));
    let mut reopened = open();
    let chunks = reopened.read_arw_region(world, region).unwrap();
    let restored = chunks.iter().find(|record| record.pos == chunk).unwrap();
    assert_eq!(restored.durability.save_gen, 1);
    assert_eq!(restored.block_entities, expected);
    for pos in positions.iter().copied().chain([barrel_above]) {
        let local = pos.local_pos().unwrap();
        assert_eq!(
            restored.sections[local.section_index().unwrap()]
                .get(local.section_block_index().unwrap()),
            state.world.block_state(pos).unwrap()
        );
    }
    reopened
        .shutdown_and_drain(Duration::from_secs(10))
        .unwrap();
}

#[cfg(test)]
#[test]
fn family_menus_scheduler_hopper_and_real_arw_roundtrip() {
    let official = Arc::new(
        OfficialData::load_from_env_or_root(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .unwrap(),
    );
    let (mut state, positions) = fixture(&official);
    let mut dispatcher = PostCommitDispatcher::new(128);
    for (i, &(name, input, _, menu, menu_id)) in MACHINES.iter().enumerate() {
        let pos = machine(i);
        let binding = resolve_binding(&state.world, &official, pos).unwrap();
        assert_eq!(binding.kind, menu);
        assert_eq!(binding.primary.0, pos);
        assert!(binding.secondary.is_none());
        assert_eq!(menu.slot_count(), if i == 3 { 27 } else { 3 });
        assert_eq!(official_menu_type_id(menu), Some(menu_id));
        push(&mut state, &mut dispatcher, &official, input_source(i));
        assert_eq!(
            slot(&state, pos, 0),
            Some(&ItemStack::new(official.item_by_name(input).unwrap(), 1))
        );
        if let Some(kind) = FurnaceKind::from_block_name(name) {
            let rules = OfficialDataFurnaceRules::for_kind(&official, kind);
            let accepted = slot(&state, pos, 0).unwrap();
            assert_eq!(
                rules.smelting_recipe(accepted).unwrap().unwrap().cook_ticks,
                200
            );
            let reject_name = if i == 1 {
                "minecraft:potato"
            } else if i == 2 {
                "minecraft:raw_iron"
            } else {
                "minecraft:dirt"
            };
            assert!(
                rules
                    .smelting_recipe(&ItemStack::new(
                        official.item_by_name(reject_name).unwrap(),
                        1
                    ))
                    .unwrap()
                    .is_none()
            );
            push(
                &mut state,
                &mut dispatcher,
                &official,
                pos.offset(-1, 0, 0).unwrap(),
            );
            assert_eq!(
                slot(&state, pos, 1),
                Some(&ItemStack::new(
                    official.item_by_name("minecraft:coal").unwrap(),
                    1
                ))
            );
            assert!(state.world.timed_block_entities().contains(&pos));
        }
    }
    run_scheduled(&mut state, &mut dispatcher, &official).unwrap();
    for i in 0..3 {
        let timing = read_furnace_timers(&state.world, &official, machine(i)).unwrap();
        assert_eq!(
            timing.timers.burn_ticks_left,
            if i == 0 { 1600 } else { 800 }
        );
        assert_eq!(timing.speed_multiplier, if i == 0 { 1.0 } else { 2.0 });
        assert_eq!(timing.cook_total, if i == 0 { 200 } else { 100 });
        assert_eq!(timing.timers.cook_progress, 1);
    }
    for _ in 1..99 {
        run_scheduled(&mut state, &mut dispatcher, &official).unwrap();
    }
    for i in 0..3 {
        assert!(slot(&state, machine(i), 2).is_none());
    }
    run_scheduled(&mut state, &mut dispatcher, &official).unwrap();
    assert!(slot(&state, machine(0), 2).is_none());
    for (i, &(_, _, result, _, _)) in MACHINES.iter().enumerate().take(3).skip(1) {
        assert_eq!(
            slot(&state, machine(i), 2),
            Some(&ItemStack::new(official.item_by_name(result).unwrap(), 1))
        );
    }
    for _ in 100..200 {
        run_scheduled(&mut state, &mut dispatcher, &official).unwrap();
    }
    assert_eq!(
        slot(&state, machine(0), 2),
        Some(&ItemStack::new(
            official.item_by_name("minecraft:iron_ingot").unwrap(),
            1
        ))
    );
    run_scheduled(&mut state, &mut dispatcher, &official).unwrap();
    for (i, &(_, _, result, _, _)) in MACHINES.iter().enumerate().take(3) {
        assert!(slot(&state, machine(i), 0).is_none());
        assert!(slot(&state, machine(i), 2).is_none());
        assert_eq!(
            slot(&state, machine(i).offset(0, -1, 0).unwrap(), 0),
            Some(&ItemStack::new(official.item_by_name(result).unwrap(), 1))
        );
    }
    let below_barrel = machine(3).offset(0, -1, 0).unwrap();
    assert_eq!(
        slot(&state, below_barrel, 0),
        Some(&ItemStack::new(
            official.item_by_name("minecraft:dirt").unwrap(),
            1
        ))
    );
    let stored_coal = slot(&state, machine(3), 26).unwrap();
    let moved_coal = slot(&state, below_barrel, 1).unwrap();
    assert_eq!(official.item_name(stored_coal.item), Some("minecraft:coal"));
    assert_eq!(moved_coal.item, stored_coal.item);
    assert_eq!(stored_coal.count + moved_coal.count, 64);
    save_and_reload(&state, official, &positions);
}

// Legacy fixtures deliberately start with actual typed persisted NBT rather
// than mutating live state outside the transaction owner.
#[cfg(test)]
#[derive(Clone)]
struct LegacyTimerSeed {
    total: Option<TypedNbtValue>,
    progress: TypedNbtValue,
    speed: Option<TypedNbtValue>,
    burn_remaining: i32,
    burn_total_override: Option<i32>,
}

#[cfg(test)]
impl LegacyTimerSeed {
    fn burning(total: Option<i32>, progress: i32) -> Self {
        Self {
            total: total.map(TypedNbtValue::Int),
            progress: TypedNbtValue::Int(progress),
            speed: None,
            burn_remaining: 150,
            burn_total_override: None,
        }
    }
}

#[cfg(test)]
struct LegacyMachine {
    pos: BlockPos,
    case: usize,
    input: arrow_game::types::ItemId,
    result: arrow_game::types::ItemId,
    fuel: arrow_game::types::ItemId,
    burn_total: u32,
    recipe_ticks: u32,
    recipe_id: String,
}

#[cfg(test)]
fn legacy_furnace_fixture(
    official: &OfficialData,
    cases: &[LegacyTimerSeed],
) -> (EngineState, Vec<LegacyMachine>) {
    assert!(!cases.is_empty() && cases.len() <= 4);
    let air = official.block_state_by_name("minecraft:air").unwrap();
    let fuel = official.item_by_name("minecraft:coal").unwrap();
    let mut dense = Box::new([air; SECTION_VOLUME]);
    let mut records = BTreeMap::new();
    let mut machines = Vec::new();
    let section = BlockPos::new(2, 68, 2)
        .local_pos()
        .unwrap()
        .section_index()
        .unwrap();
    for (kind_index, &(name, input, result, _, _)) in MACHINES.iter().take(3).enumerate() {
        let kind = FurnaceKind::from_block_name(name).unwrap();
        let input = official.item_by_name(input).unwrap();
        let result = official.item_by_name(result).unwrap();
        let recipe = official.cooking_recipe_for(kind, input).unwrap();
        assert_eq!(recipe.result, result);
        assert_eq!(recipe.result_count, 1);
        assert_eq!(recipe.cooking_ticks, 200);
        let rules = OfficialDataFurnaceRules::for_kind(official, kind);
        let fuel_rule = rules.fuel(&ItemStack::new(fuel, 2)).unwrap().unwrap();
        assert!(fuel_rule.burn_ticks > 150);
        for (case, seed) in cases.iter().enumerate() {
            let pos = BlockPos::new(
                2 + 4 * i32::try_from(case).unwrap(),
                68,
                2 + 4 * i32::try_from(kind_index).unwrap(),
            );
            let state = official
                .block_state_by_name(&format!("{name}[lit=true]"))
                .unwrap();
            let local = pos.local_pos().unwrap();
            assert_eq!(local.section_index(), Some(section));
            dense[local.section_block_index().unwrap()] = state;
            let be_kind = official
                .block_entity_type_for_state(state)
                .and_then(|id| official.block_entity_type_name(id))
                .unwrap();
            let mut nbt = TypedNbtCompound::new();
            nbt.insert("cooking_time_spent", seed.progress.clone());
            if let Some(total) = &seed.total {
                nbt.insert("cooking_total_time", total.clone());
            }
            if let Some(speed) = &seed.speed {
                nbt.insert("speed_multiplier", speed.clone());
            }
            nbt.insert(
                "lit_time_remaining",
                TypedNbtValue::Int(seed.burn_remaining),
            );
            nbt.insert(
                "lit_total_time",
                TypedNbtValue::Int(
                    seed.burn_total_override
                        .unwrap_or_else(|| i32::try_from(fuel_rule.burn_ticks).unwrap()),
                ),
            );
            let mut slots = SlotBox::new(3).unwrap();
            slots.set_slot(0, Some(ItemStack::new(input, 1))).unwrap();
            slots.set_slot(1, Some(ItemStack::new(fuel, 2))).unwrap();
            let generation = BlockEntityGen(u64::try_from(machines.len()).unwrap() + 1);
            assert!(
                records
                    .insert(
                        local,
                        BlockEntityData::with_container(be_kind.to_owned(), generation, nbt, slots,)
                    )
                    .is_none()
            );
            machines.push(LegacyMachine {
                pos,
                case,
                input,
                result,
                fuel,
                burn_total: fuel_rule.burn_ticks,
                recipe_ticks: recipe.cooking_ticks,
                recipe_id: recipe.recipe_id.clone(),
            });
        }
    }
    let mut allocator = WorldIncarnationAllocator::new(NonZeroU64::new(1).unwrap());
    let mut world = allocator.create_world(4).unwrap();
    let air = Arc::new(ChunkSection::filled(air));
    let mut sections = vec![air; SECTION_COUNT];
    sections[section] = Arc::new(ChunkSection::from_blocks(dense));
    world
        .insert_chunk(
            machines[0].pos.chunk_pos(),
            Chunk::new(sections.into_boxed_slice(), records).unwrap(),
        )
        .unwrap();
    world.finish_startup_restore();
    (
        EngineState {
            world,
            players: PlayerStore::new(),
            entities: EntityStore::new(EntityId(1)),
            shared: SharedStore::new(),
        },
        machines,
    )
}

#[cfg(test)]
struct LegacyDisk {
    root: TempRoot,
    world: WorldStorageKey,
    region: RegionCoord,
    schema: WalSchemaBinding,
    store: Arc<ArwV2RegionStore>,
    baseline: BTreeMap<(WorldStorageKey, RegionCoord), ArwV2ArchiveInput>,
}

#[cfg(test)]
impl LegacyDisk {
    fn new(official: Arc<OfficialData>, chunk: arrow_game::types::ChunkPos) -> Self {
        let root = TempRoot(
            std::env::temp_dir().join(format!("arrow-legacy-furnace-{}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir(&root.0).unwrap();
        let world = WorldStorageKey::new("minecraft:overworld").unwrap();
        let region = RegionCoord::from_chunk(chunk.x, chunk.z);
        let schema = WalSchemaBinding {
            data_version: DATA_VERSION_26_3 as u32,
            palette_hash: official.blocks_report_sha256(),
        };
        let store = Arc::new(
            ArwV2RegionStore::new(official, schema, Arc::new(ZlibCompressor::default())).unwrap(),
        );
        let baseline = BTreeMap::from([(
            (world.clone(), region),
            ArwV2ArchiveInput {
                region,
                grid: BucketGrid::Grid4x4,
                data_version: DATA_VERSION_26_3 as u32,
                section_min_y: MIN_SECTION_Y as i16,
                section_count: SECTION_COUNT as u16,
                palettes: GlobalPalettes {
                    blocks: vec!["minecraft:air".into()],
                    biomes: vec!["minecraft:plains".into()],
                },
                chunks: vec![ArwV2ChunkInput {
                    cx: chunk.x,
                    cz: chunk.z,
                    block_sections: {
                        let air = Arc::new(CompactSection::Uniform(0));
                        vec![air; SECTION_COUNT]
                    },
                    biome_sections: vec![[0; BIOME_SECTION_VOLUME]; SECTION_COUNT],
                    block_entities: Vec::new(),
                    wire_cache: None,
                }],
            },
        )]);
        Self {
            root,
            world,
            region,
            schema,
            store,
            baseline,
        }
    }

    fn open(&self) -> PersistHandle {
        let handle = PersistHandle::open_or_bootstrap_arw_v2(
            &self.root.0,
            4,
            self.schema,
            Arc::clone(&self.store),
            Arc::new(StdDirectorySync),
            self.baseline.clone(),
        )
        .unwrap();
        assert!(handle.arw_only());
        handle
    }

    /// Actual ARW+WAL checkpoint and typed reopen, followed by the same
    /// world-owner restore boundary used at startup. SaveGen remains
    /// separate from the fresh runtime chunk revision/incarnation.
    fn save_reload(
        &self,
        state: &EngineState,
        machines: &[LegacyMachine],
        generation: u64,
    ) -> EngineState {
        let chunk = machines[0].pos.chunk_pos();
        let expected = machines
            .iter()
            .map(|m| {
                (
                    m.pos.local_pos().unwrap(),
                    state.world.block_entity(m.pos).unwrap().clone(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let blocks = machines
            .iter()
            .map(|m| {
                (
                    m.pos.local_pos().unwrap(),
                    state.world.block_state(m.pos).unwrap(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let block_entities = expected
            .iter()
            .map(|(&local, be)| (local, Some(PersistedBlockEntity::from_live(be).unwrap())))
            .collect();
        let mut worker = self.open();
        worker
            .try_submit(PersistCommand::SaveCoupled {
                tx_id: generation,
                ops: vec![CoupledSaveOp::ArwChunk {
                    world: self.world.clone(),
                    record: ArwChunkDeltaRecord {
                        schema_version: PERSIST_SCHEMA_VERSION,
                        chunk,
                        save_gen: SaveGen(generation),
                        blocks: blocks.clone(),
                        block_entities,
                    },
                }],
            })
            .unwrap();
        let report = worker.shutdown_and_drain(Duration::from_secs(10)).unwrap();
        assert!(report.events.iter().any(|event| matches!(event,
            PersistEvent::CoupledSaved { tx_id, generations }
            if *tx_id == generation && generations.as_slice() ==
                [(PersistKey::Chunk { world: self.world.clone(), chunk }, SaveGen(generation))])));
        assert_eq!(
            (
                report.metrics.pending_commands,
                report.metrics.pending_saves,
                report.metrics.unresolved_failed_saves,
                report.metrics.failed
            ),
            (0, 0, 0, 0)
        );

        let mut reopened = self.open();
        let incarnation = reopened.load_and_bump_world_incarnation().unwrap();
        let rows = reopened
            .read_arw_region(self.world.clone(), self.region)
            .unwrap();
        assert_eq!(rows.len(), 1);
        let restored = rows.into_iter().next().unwrap();
        assert_eq!(restored.pos, chunk);
        assert_eq!(restored.durability.save_gen, generation);
        assert_eq!(restored.block_entities, expected);
        for (&local, &state) in &blocks {
            assert_eq!(
                restored.sections[local.section_index().unwrap()]
                    .get(local.section_block_index().unwrap()),
                state
            );
        }
        let drained = reopened
            .shutdown_and_drain(Duration::from_secs(10))
            .unwrap();
        assert_eq!(
            (
                drained.metrics.pending_commands,
                drained.metrics.pending_saves,
                drained.metrics.unresolved_failed_saves,
                drained.metrics.failed
            ),
            (0, 0, 0, 0)
        );
        let mut world = WorldState::new_with_incarnation(4, incarnation);
        let revision = arrow_game::types::ChunkRev(world.revision().0.checked_add(1).unwrap());
        let restored_chunk = Chunk::with_biome(
            restored.sections,
            restored.biome,
            restored.block_entities,
            revision,
        )
        .unwrap();
        world
            .restore_arw_chunk(chunk, restored_chunk, restored.durability.be_gen_high_water)
            .unwrap();
        world.finish_startup_restore();
        for m in machines {
            assert!(world.timed_block_entities().contains(&m.pos));
            assert_eq!(
                world.block_entity(m.pos),
                expected.get(&m.pos.local_pos().unwrap())
            );
        }
        EngineState {
            world,
            players: PlayerStore::new(),
            entities: EntityStore::new(EntityId(1)),
            shared: SharedStore::new(),
        }
    }
}

#[cfg(test)]
fn assert_legacy_machine(
    state: &EngineState,
    official: &OfficialData,
    machine: &LegacyMachine,
    seed: &LegacyTimerSeed,
    elapsed: u32,
) {
    let saved_total = match &seed.total {
        None => 0,
        Some(TypedNbtValue::Int(total)) => u32::try_from(*total).unwrap(),
        other => panic!("invalid positive test fixture {other:?}"),
    };
    let TypedNbtValue::Int(progress) = seed.progress else {
        panic!("invalid fixture progress");
    };
    let saved_progress = u32::try_from(progress).unwrap();
    // Pinned already-lit serverTick increments then compares with the
    // SAVED threshold; zero completes on the first eligible tick.
    let completion_tick = saved_total.saturating_sub(saved_progress).max(1);
    let complete = elapsed >= completion_tick;
    let timing = read_furnace_timers(&state.world, official, machine.pos).unwrap();
    assert_eq!(
        timing.timers.burn_ticks_left,
        u32::try_from(seed.burn_remaining).unwrap() - elapsed
    );
    assert_eq!(timing.timers.fuel_total, machine.burn_total);
    assert_eq!(timing.speed_multiplier, 1.0);
    assert_eq!(
        timing.cook_total,
        if complete {
            machine.recipe_ticks
        } else {
            saved_total
        }
    );
    assert_eq!(
        timing.timers.cook_progress,
        if complete {
            0
        } else {
            saved_progress + elapsed
        }
    );
    assert_eq!(
        slot(state, machine.pos, 0),
        (!complete)
            .then(|| ItemStack::new(machine.input, 1))
            .as_ref()
    );
    assert_eq!(
        slot(state, machine.pos, 1),
        Some(&ItemStack::new(machine.fuel, 2))
    );
    assert_eq!(
        slot(state, machine.pos, 2),
        complete.then(|| ItemStack::new(machine.result, 1)).as_ref()
    );
    let be = state.world.block_entity(machine.pos).unwrap();
    match (complete, be.nbt.get("RecipesUsed")) {
        (false, None) => {}
        (true, Some(TypedNbtValue::Compound(recipes))) => {
            assert_eq!(recipes.iter().count(), 1);
            assert_eq!(
                recipes.get(&machine.recipe_id),
                Some(&TypedNbtValue::Int(1))
            );
        }
        other => panic!("unexpected recipe-use evidence {other:?}"),
    }
    assert_eq!(
        official
            .block_state_properties(state.world.block_state(machine.pos).unwrap())
            .unwrap()
            .get("lit")
            .map(String::as_str),
        Some("true")
    );
}

#[cfg(test)]
#[test]
fn legacy_burning_family_saved_threshold_and_mid_cook_arw_restart() {
    let official = Arc::new(
        OfficialData::load_from_env_or_root(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .unwrap(),
    );
    let cases = [
        LegacyTimerSeed::burning(None, 0),
        LegacyTimerSeed::burning(None, 17),
        LegacyTimerSeed::burning(Some(0), 17),
        LegacyTimerSeed::burning(Some(100), 37),
    ];
    let (seeded, machines) = legacy_furnace_fixture(&official, &cases);
    let disk = LegacyDisk::new(Arc::clone(&official), machines[0].pos.chunk_pos());
    let mut state = disk.save_reload(&seeded, &machines, 1);
    let mut dispatcher = PostCommitDispatcher::new(128);
    for m in &machines {
        assert_legacy_machine(&state, &official, m, &cases[m.case], 0);
    }
    for elapsed in 1..=13 {
        assert_eq!(
            run_scheduled(&mut state, &mut dispatcher, &official)
                .unwrap()
                .len(),
            machines.len()
        );
        for m in &machines {
            assert_legacy_machine(&state, &official, m, &cases[m.case], elapsed);
        }
    }
    // The mismatched positive total is still 100 and progress exactly 50
    // at this durable boundary; no normalization or extra fuel on reload.
    let dirty = state
        .world
        .dirty_be_positions(machines[0].pos.chunk_pos())
        .unwrap();
    assert!(
        machines
            .iter()
            .all(|m| dirty.contains(&m.pos.local_pos().unwrap()))
    );
    state = disk.save_reload(&state, &machines, 2);
    dispatcher = PostCommitDispatcher::new(128);
    for m in &machines {
        assert_legacy_machine(&state, &official, m, &cases[m.case], 13);
    }
    for elapsed in 14..=64 {
        assert_eq!(
            run_scheduled(&mut state, &mut dispatcher, &official)
                .unwrap()
                .len(),
            machines.len()
        );
        for m in &machines {
            assert_legacy_machine(&state, &official, m, &cases[m.case], elapsed);
        }
    }
    let restored = disk.save_reload(&state, &machines, 3);
    for m in &machines {
        assert_legacy_machine(&restored, &official, m, &cases[m.case], 64);
    }
}

#[cfg(test)]
#[test]
fn malformed_legacy_furnace_timers_still_fail_closed() {
    use crate::features::container::{ContainerFeatureError, plan_furnace_tick_tx};
    use arrow_game::container::ContainerPlanError;
    let official =
        OfficialData::load_from_env_or_root(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .unwrap();
    let valid = LegacyTimerSeed::burning(Some(0), 17);
    let cases = [
        (
            LegacyTimerSeed::burning(Some(-1), 17),
            Some("cooking_total_time"),
        ),
        (
            LegacyTimerSeed {
                total: Some(TypedNbtValue::FloatBits(0)),
                ..valid.clone()
            },
            Some("cooking_total_time"),
        ),
        (
            LegacyTimerSeed::burning(Some(0), -1),
            Some("cooking_time_spent"),
        ),
        (
            LegacyTimerSeed {
                progress: TypedNbtValue::FloatBits(0),
                ..valid.clone()
            },
            Some("cooking_time_spent"),
        ),
        (
            LegacyTimerSeed {
                speed: Some(TypedNbtValue::FloatBits(f32::NAN.to_bits())),
                ..valid.clone()
            },
            Some("speed_multiplier"),
        ),
        (
            LegacyTimerSeed {
                speed: Some(TypedNbtValue::FloatBits(3.0f32.to_bits())),
                ..valid.clone()
            },
            Some("speed_multiplier"),
        ),
        (
            LegacyTimerSeed {
                burn_total_override: Some(149),
                ..valid.clone()
            },
            None,
        ),
        (LegacyTimerSeed::burning(Some(100), 100), None),
        (LegacyTimerSeed::burning(Some(0), 200), None),
        (
            LegacyTimerSeed {
                burn_remaining: 0,
                ..valid
            },
            None,
        ),
    ];
    for (seed, expected_field) in cases {
        let (mut state, machines) = legacy_furnace_fixture(&official, &[seed]);
        let before = machines
            .iter()
            .map(|m| {
                (
                    m.pos,
                    state.world.block_state(m.pos),
                    state.world.block_entity(m.pos).unwrap().clone(),
                )
            })
            .collect::<Vec<_>>();
        for machine in &machines {
            let error = plan_furnace_tick_tx(&state.world, &official, machine.pos).unwrap_err();
            match expected_field {
                Some(key) => assert!(
                    matches!(error, ContainerFeatureError::InvalidField { pos, key: actual }
                    if pos == machine.pos && actual == key)
                ),
                None => assert!(matches!(
                    error,
                    ContainerFeatureError::Plan(ContainerPlanError::InvalidFurnaceState)
                )),
            }
            assert!(read_furnace_timers(&state.world, &official, machine.pos).is_err());
        }
        let mut dispatcher = PostCommitDispatcher::new(128);
        assert!(
            run_scheduled(&mut state, &mut dispatcher, &official)
                .unwrap()
                .is_empty()
        );
        for (pos, block, be) in before {
            assert_eq!(state.world.block_state(pos), block);
            assert_eq!(state.world.block_entity(pos), Some(&be));
        }
        assert!(
            state
                .world
                .dirty_be_positions(machines[0].pos.chunk_pos())
                .is_none()
        );
    }
}
