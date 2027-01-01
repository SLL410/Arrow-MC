use super::*;

#[test]
fn distinct_ids_round_trip_and_revisions_advance_only_by_one() {
    assert_eq!(BlockStateId::AIR, BlockStateId(0));
    let key = EntityKey {
        id: EntityId(u64::MAX),
        r#gen: EntityGen(17),
    };
    let encoded = serde_json::to_string(&key).unwrap();
    let decoded: EntityKey = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, key);
    assert_ne!(
        key,
        EntityKey {
            r#gen: EntityGen(18),
            ..key
        }
    );

    assert_eq!(ChunkRev(7).next(), ChunkRev(8));
    assert_eq!(WorldRev(7).next(), WorldRev(8));
    assert_eq!(InventoryRev(7).next(), InventoryRev(8));
    assert_eq!(BlockEntityGen(7).next(), BlockEntityGen(8));
    assert_eq!(ConnGen(7).next(), ConnGen(8));
    assert_eq!(SaveGen(7).next(), SaveGen(8));
}

#[test]
fn local_position_and_section_indices_enforce_world_bounds() {
    let corner = BlockPos::new(-1, -64, -17);
    assert_eq!(corner.chunk_pos(), ChunkPos::new(-1, -2));
    let local = corner.local_pos().unwrap();
    assert_eq!(local, LocalPos::new(15, -64, 15).unwrap());
    assert_eq!(local.section_index(), Some(0));
    assert_eq!(local.section_block_index(), Some(255));

    let top = LocalPos::new(15, 319, 15).unwrap();
    assert_eq!(top.section_index(), Some(23));
    assert_eq!(top.section_block_index(), Some(4095));
    assert!(LocalPos::new(16, 0, 0).is_none());
    assert!(LocalPos::new(0, -65, 0).is_none());
    assert!(LocalPos::new(0, 320, 0).is_none());
    assert!(LocalPos::new(0, 0, 16).is_none());
    assert!(BlockPos::new(0, i32::MIN, 0).local_pos().is_none());
    let invalid = LocalPos { x: 16, y: 0, z: 1 };
    assert_eq!(invalid.section_index(), None);
    assert_eq!(invalid.section_block_index(), None);
    assert_eq!(BlockPos::new(i32::MAX, 0, 0).offset(1, 0, 0), None);
}

#[test]
fn seeded_rng_repeats_and_output_stays_in_requested_ranges() {
    let mut first = DeterministicRng::from_seed(0);
    let mut second = DeterministicRng::from_seed(0);
    let mut different = DeterministicRng::from_seed(1);
    let mut differed = false;
    for bound in [1, 3, 17, u32::MAX] {
        for _ in 0..128 {
            let sample = first.next_u64();
            assert_eq!(sample, second.next_u64());
            differed |= sample != different.next_u64();
            let ranged = first.gen_range_u32(bound);
            assert_eq!(ranged, second.gen_range_u32(bound));
            assert!(ranged < bound);
            let fraction = first.next_f32();
            assert_eq!(fraction, second.next_f32());
            assert!((0.0..1.0).contains(&fraction));
        }
    }
    assert!(differed);
}

#[test]
fn footprint_merges_real_write_membership_without_overgranting_blocks() {
    let target = BlockPos::new(-1, 2, 0);
    let untouched = BlockPos::new(-2, 2, 0);
    let mut footprint = Footprint::new();
    assert!(footprint.is_empty());
    footprint.record_block(target);
    footprint.record_block(target);
    assert!(footprint.contains_block(target));
    assert!(footprint.contains_chunk(target.chunk_pos()));
    assert!(!footprint.contains_block(untouched));
    assert_eq!(footprint.blocks().len(), 1);

    let mut other = Footprint::new();
    other.record_player(PlayerId(10));
    other.record_entity(EntityId(5));
    footprint.merge(&other);
    assert!(!footprint.is_empty());
    assert!(footprint.contains_player(PlayerId(10)));
    assert!(footprint.contains_entity(EntityId(5)));
    assert!(!footprint.contains_player(PlayerId(5)));
    assert!(!footprint.contains_entity(EntityId(10)));
}

#[test]
fn counted_reads_include_unloaded_positions_without_conflating_them_with_air() {
    struct OneBlockView;
    impl BlockRead for OneBlockView {
        fn block_state(&self, pos: BlockPos) -> Option<BlockStateId> {
            match pos.x {
                0 => Some(BlockStateId(11)),
                1 => Some(BlockStateId::AIR),
                _ => None,
            }
        }
    }

    let world = OneBlockView;
    let mut reader = CountingBlockRead::new(&world);
    assert_eq!(reader.lookups(), 0);
    assert_eq!(
        reader.block_state(BlockPos::new(0, 0, 0)),
        Some(BlockStateId(11))
    );
    assert_eq!(
        reader.block_state(BlockPos::new(1, 0, 0)),
        Some(BlockStateId::AIR)
    );
    assert_eq!(reader.block_state(BlockPos::new(2, 0, 0)), None);
    assert_eq!(reader.lookups(), 3);
}

#[test]
fn tool_info_preserves_copper_and_tierless_tools() {
    for expected in [
        ToolInfo {
            kind: ToolKind::Pickaxe,
            tier: Some(ToolTier::Copper),
            speed: 5.0,
        },
        ToolInfo {
            kind: ToolKind::Shears,
            tier: None,
            speed: 15.0,
        },
    ] {
        let encoded = serde_json::to_string(&expected).unwrap();
        let decoded: ToolInfo = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, expected);
    }
}
