use super::{resolve_binding, resolve_open_binding};
use crate::{
    engine::packets::EventFreeHooks,
    flow::{CommitExecutor, FlowOutcome, FlowRunner, PostCommitDispatcher},
    official::OfficialData,
    state::{
        entity::EntityStore,
        player::PlayerStore,
        shared::SharedStore,
        world::{BlockEntityData, Chunk, ChunkSection, SECTION_COUNT, SECTION_VOLUME, WorldState},
    },
};
use arrow_game::{
    change::{MutationCause, PlannedTxBuilder, Precondition, StateOp},
    item::{ItemStack, SlotBox},
    types::{BlockEntityGen, BlockPos, BlockRead, BlockStateId, ChunkPos, EntityId},
};
use arrow_world::nbt::TypedNbtCompound;
use std::{collections::BTreeMap, num::NonZeroU64, path::Path, sync::Arc};

const LEFT: BlockPos = BlockPos::new(4, 64, 4);
const RIGHT: BlockPos = BlockPos::new(5, 64, 4);
const ABOVE_LEFT: BlockPos = BlockPos::new(4, 65, 4);
const ABOVE_RIGHT: BlockPos = BlockPos::new(5, 65, 4);

fn fixture(official: &OfficialData, blocks: &[(BlockPos, &str, Option<usize>)]) -> WorldState {
    let mut dense = Box::new([BlockStateId::AIR; SECTION_VOLUME]);
    let section_index = LEFT.local_pos().unwrap().section_index().unwrap();
    let mut entities = BTreeMap::new();
    for (index, &(pos, name, capacity)) in blocks.iter().enumerate() {
        let local = pos.local_pos().unwrap();
        assert_eq!(local.section_index(), Some(section_index));
        let state = official.block_state_by_name(name).unwrap();
        dense[local.section_block_index().unwrap()] = state;
        if let Some(capacity) = capacity {
            let kind = official
                .block_entity_type_for_state(state)
                .and_then(|id| official.block_entity_type_name(id))
                .unwrap();
            let mut slots = SlotBox::new(capacity).unwrap();
            slots
                .set_slot(
                    0,
                    Some(ItemStack::new(official.item_by_name("stone").unwrap(), 3)),
                )
                .unwrap();
            let data = BlockEntityData::with_container(
                kind.to_owned(),
                BlockEntityGen(u64::try_from(index).unwrap() + 1),
                TypedNbtCompound::new(),
                slots,
            );
            assert!(entities.insert(local, data).is_none());
        }
    }
    let air = Arc::new(ChunkSection::filled(BlockStateId::AIR));
    let mut sections = vec![air; SECTION_COUNT];
    sections[section_index] = Arc::new(ChunkSection::from_blocks(dense));
    let mut world = WorldState::new_with_incarnation(8, NonZeroU64::new(1).unwrap());
    world
        .insert_chunk(
            ChunkPos::new(0, 0),
            Chunk::new(sections.into_boxed_slice(), entities).unwrap(),
        )
        .unwrap();
    world
}

fn check_binding(official: &OfficialData, world: &WorldState, pos: BlockPos, blocked: bool) {
    let before = world.block_entity(pos).unwrap().clone();
    // The active-menu binding must remain valid even with obstruction.
    let binding = resolve_binding(world, official, pos).unwrap();
    let opening = resolve_open_binding(world, official, pos);
    if blocked {
        assert!(opening.is_err());
    } else {
        assert_eq!(opening.unwrap(), binding);
    }
    assert_eq!(world.block_entity(pos), Some(&before));
}

fn remove_obstruction(official: &OfficialData, world: &mut WorldState, pos: BlockPos) {
    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    plan.require(Precondition::BlockStateIs {
        pos,
        expected: world.block_state(pos).unwrap(),
    });
    plan.push(StateOp::SetBlock {
        pos,
        state: BlockStateId::AIR,
    })
    .unwrap();
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    let mut shared = SharedStore::new();
    let mut dispatcher = PostCommitDispatcher::new(64);
    let mut executor = CommitExecutor::new_with_official(
        world,
        &mut players,
        &mut entities,
        &mut shared,
        &mut dispatcher,
        official,
    );
    let mut hooks = EventFreeHooks::default();
    assert!(matches!(
        FlowRunner::run(&mut executor, Ok(plan.build()), &mut hooks),
        FlowOutcome::Applied(_)
    ));
    assert!(hooks.into_fault().is_none());
}

#[test]
fn chest_open_obstruction_uses_vanilla_conductor_and_both_halves() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let official = OfficialData::load_from_env_or_root(root).unwrap();
    // Explicit overrides and cached collision shape differ (e.g. glass,
    // redstone block, mud). Exercise the actual state property variants.
    for (above, capacity, blocked) in [
        ("stone", None, true),
        ("glass", None, false),
        ("redstone_block", None, false),
        ("mud", None, true),
        ("soul_sand", None, true),
        ("stone_slab[type=bottom]", None, false),
        ("stone_slab[type=top]", None, false),
        ("stone_slab[type=double]", None, true),
        (
            "stone_stairs[facing=north,half=bottom,shape=straight]",
            None,
            false,
        ),
        ("chest[type=single]", Some(27), false),
    ] {
        let world = fixture(
            &official,
            &[
                (LEFT, "chest[type=single]", Some(27)),
                (ABOVE_LEFT, above, capacity),
            ],
        );
        check_binding(&official, &world, LEFT, blocked);
    }
    for name in ["chest", "trapped_chest"] {
        let left = format!("{name}[type=left,facing=north]");
        let right = format!("{name}[type=right,facing=north]");
        for obstructed in [ABOVE_LEFT, ABOVE_RIGHT] {
            let mut world = fixture(
                &official,
                &[
                    (LEFT, &left, Some(27)),
                    (RIGHT, &right, Some(27)),
                    (obstructed, "stone", None),
                ],
            );
            let preimage = [LEFT, RIGHT].map(|pos| world.block_entity(pos).unwrap().clone());
            check_binding(&official, &world, LEFT, true);
            check_binding(&official, &world, RIGHT, true);
            remove_obstruction(&official, &mut world, obstructed);
            assert_eq!(world.block_state(obstructed), Some(BlockStateId::AIR));
            check_binding(&official, &world, LEFT, false);
            check_binding(&official, &world, RIGHT, false);
            for (pos, before) in [LEFT, RIGHT].into_iter().zip(preimage) {
                assert_eq!(world.block_entity(pos), Some(&before));
            }
        }
    }
    for (name, capacity, blocked) in [
        ("trapped_chest[type=single]", 27, true),
        ("furnace", 3, false),
        ("hopper", 5, false),
    ] {
        let world = fixture(
            &official,
            &[(LEFT, name, Some(capacity)), (ABOVE_LEFT, "stone", None)],
        );
        check_binding(&official, &world, LEFT, blocked);
    }
}
