use std::sync::Arc;

use arrow_game::types::{BlockEntityGen, BlockPos, BlockRead, BlockStateId, ChunkPos, EntityGen,
    EntityId, EntityKey, PlayerId, Vec3d};
use super::*;

fn origin() -> ChunkPos {
    ChunkPos { x: 0, z: 0 }
}

fn section_pos(index: usize) -> BlockPos {
    BlockPos { x: (index % 16) as i32, y: -64 + (index / 256) as i32, z: ((index / 16) % 16) as i32 }
}

fn lighting_image(value: u8) -> LightResult {
    LightResult {
        sky_light: vec![vec![value; SECTION_VOLUME / 2]; SECTION_COUNT],
        block_light: vec![vec![value; SECTION_VOLUME / 2]; SECTION_COUNT],
    }
}

fn lighting_job(world: &mut WorldState) -> Box<BackgroundJob> {
    match world.request_background(origin(), BackgroundKind::Lighting) {
        BackgroundRequest::Started(job) => job,
        other => panic!("expected real lighting snapshot, got {other:?}"),
    }
}

#[test]
fn thousand_same_section_edits_clone_at_most_once() {
    let mut world = WorldState::new(2);
    world.insert_chunk(origin(), Chunk::filled(BlockStateId::AIR)).expect("load");
    let old = match world.request_background(origin(), BackgroundKind::Encode) {
        BackgroundRequest::Started(job) => job,
        other => panic!("expected snapshot, got {other:?}"),
    };
    let old_section = Arc::clone(&world.chunk(origin()).expect("loaded").sections[0]);
    let unchanged = Arc::clone(&world.chunk(origin()).expect("loaded").sections[1]);
    let before = world.revision();
    world.begin_tick();
    let mut stage = world.stage_tick();
    for i in 0..1000 {
        stage.set_block(section_pos(i), BlockStateId(23)).expect("stage block");
    }
    let change = stage.commit().expect("apply batch");
    assert_eq!(change.blocks_changed, 1000);
    assert_eq!(change.chunks_changed, 1);
    assert_eq!(world.metrics().sections_cloned_tick, 1);
    assert_eq!(world.metrics().blocks_changed_tick, 1000);
    assert_ne!(world.revision(), before);
    let chunk = world.chunk(origin()).expect("loaded");
    assert!(!Arc::ptr_eq(&chunk.sections[0], &old_section));
    assert!(Arc::ptr_eq(&chunk.sections[1], &unchanged));
    assert_eq!(world.metrics().stale_arc_snapshots, 1);
    let snapshot = &old.snapshots()[0].1;
    for i in 0..1000 {
        assert_eq!(world.block_state(section_pos(i)), Some(BlockStateId(23)));
        assert_eq!(snapshot.section(0).expect("old section").blocks()[i], BlockStateId::AIR);
    }
    assert_eq!(world.block_state(section_pos(1000)), Some(BlockStateId::AIR));
    assert_eq!(world.finish_background(*old).expect("own encode job"),
        BackgroundCompletion::Completed { current: false, refresh_required: true });
    drop(old_section);
    world.begin_tick();
    assert_eq!(world.metrics().stale_arc_snapshots, 0);
    let rev = world.revision();
    let mut repeated = world.stage_tick();
    repeated.set_block(section_pos(0), BlockStateId(23)).expect("unchanged");
    assert_eq!(repeated.commit().expect("no-op").blocks_changed, 0);
    assert_eq!(world.revision(), rev);
    assert_eq!(world.metrics().sections_cloned_tick, 0);
}

#[test]
fn dropped_or_failed_stager_preserves_blocks_and_revisions() {
    let mut world = WorldState::new(2);
    world.insert_chunk(origin(), Chunk::filled(BlockStateId::AIR)).expect("load");
    let rev = world.revision();
    let chunk_rev = world.chunk(origin()).expect("loaded").revision();
    let mut stage = world.stage_tick();
    stage.set_block(section_pos(0), BlockStateId(44)).expect("stage");
    drop(stage);
    assert_eq!(world.block_state(section_pos(0)), Some(BlockStateId::AIR));
    assert_eq!(world.revision(), rev);
    assert_eq!(world.chunk(origin()).expect("loaded").revision(), chunk_rev);
    assert_eq!(world.metrics().blocks_changed_tick, 0);
    let mut stage = world.stage_tick();
    stage.set_block(section_pos(0), BlockStateId(44)).expect("stage");
    assert_eq!(stage.set_block(BlockPos { x: 16, y: 0, z: 0 }, BlockStateId(44)), Err(WorldError::UnloadedChunk));
    assert_eq!(stage.commit(), Err(WorldError::UnloadedChunk));
    assert_eq!(world.block_state(section_pos(0)), Some(BlockStateId::AIR));
    assert_eq!(world.block_state(BlockPos { x: 16, y: 0, z: 0 }), None);
    assert_eq!(world.revision(), rev);

    let pos = section_pos(0);
    let data = BlockEntityData { kind: "test:storage".into(), r#gen: BlockEntityGen(1), nbt: Default::default() };
    let mut stage = world.stage_tick();
    stage.set_block(pos, BlockStateId(44)).expect("stage block");
    stage.set_block_entity(pos, Some(data.clone())).expect("stage entity");
    stage.commit().expect("apply together");
    let rev = world.revision();
    let mut stage = world.stage_tick();
    stage.set_block(pos, BlockStateId::AIR).expect("stage block");
    assert_eq!(stage.commit(), Err(WorldError::MissingBlockEntityDisposition));
    assert_eq!(world.block_state(pos), Some(BlockStateId(44)));
    assert_eq!(world.chunk(origin()).expect("loaded").block_entities().get(&pos.local_pos().expect("valid local")), Some(&data));
    assert_eq!(world.revision(), rev);
}

#[test]
fn neighbor_revision_rejects_stale_light_and_coalesces() {
    let mut world = WorldState::new(1);
    for z in -1..=1 {
        for x in -1..=1 {
            world.insert_chunk(ChunkPos { x, z }, Chunk::filled(BlockStateId::AIR)).expect("load");
        }
    }
    let old = lighting_job(&mut world);
    assert_eq!(old.snapshots().len(), 9);

    // Equal numeric ticket fields in two independently loaded worlds must
    // not authorize consuming the other world's dispatch or light image.
    let mut other_world = WorldState::new(1);
    for z in -1..=1 {
        for x in -1..=1 {
            other_world.insert_chunk(ChunkPos { x, z }, Chunk::filled(BlockStateId::AIR)).expect("load other world");
        }
    }
    let other = lighting_job(&mut other_world);
    assert_eq!(old.ticket(), other.ticket(), "numeric fields intentionally collide");
    let old = other_world.finish_lighting(*old, lighting_image(0x12)).expect_err("wrong world");
    let old = other_world.finish_background(*old).expect_err("wrong world");
    let old = other_world.abort_background(*old).expect_err("wrong world");
    assert_eq!(other_world.metrics().pending_bg_jobs, 1);
    assert_eq!(world.metrics().pending_bg_jobs, 1);
    assert_eq!(other_world.metrics().revision_mismatch_discards, 0);
    assert!(other_world.light(origin()).is_none());
    assert!(world.light(origin()).is_none());
    assert_eq!(other_world.finish_lighting(*other, lighting_image(0x11)).expect("other world's own job"),
        BackgroundCompletion::LightAccepted { refresh_required: false });
    assert_eq!(other_world.light(origin()).expect("other light").0[0][0], 0x11);

    assert!(matches!(world.request_background(origin(), BackgroundKind::Lighting), BackgroundRequest::Coalesced));
    assert_eq!(world.metrics().pending_bg_jobs, 1);
    assert!(matches!(world.request_background(origin(), BackgroundKind::Save), BackgroundRequest::AtCapacity));
    let neighbor = BlockPos { x: 16, y: -64, z: 16 };
    let mut stage = world.stage_tick();
    stage.set_block(neighbor, BlockStateId(34)).expect("neighbor edit");
    stage.commit().expect("apply neighbor");
    assert_eq!(world.metrics().stale_arc_snapshots, 1);
    assert!(matches!(world.request_background(origin(), BackgroundKind::Lighting), BackgroundRequest::Coalesced));
    assert_eq!(world.metrics().pending_bg_jobs, 2);
    assert_eq!(world.finish_lighting(*old, lighting_image(0x33)).expect("own stale job"),
        BackgroundCompletion::LightDiscarded { refresh_required: true });
    assert_eq!(world.metrics().revision_mismatch_discards, 1);
    assert_eq!(world.metrics().stale_arc_snapshots, 0);
    assert_eq!(world.metrics().pending_bg_jobs, 0);
    assert!(world.light(origin()).is_none());

    let fresh = lighting_job(&mut world);
    assert_eq!(world.finish_lighting(*fresh, lighting_image(0x77)).expect("own current job"),
        BackgroundCompletion::LightAccepted { refresh_required: false });
    let (sky, block) = world.light(origin()).expect("current light");
    assert_eq!(sky[0][0], 0x77);
    assert_eq!(block[0][0], 0x77);
    let fresh = lighting_job(&mut world);
    let adjacent = ChunkPos { x: -1, z: 0 };
    world.remove_chunk(adjacent).expect("unload");
    world.insert_chunk(adjacent, Chunk::filled(BlockStateId::AIR)).expect("reload");
    assert!(world.light(origin()).is_none());
    assert_eq!(world.finish_lighting(*fresh, lighting_image(0x55)).expect("own stale job"),
        BackgroundCompletion::LightDiscarded { refresh_required: true });
    assert_eq!(world.metrics().revision_mismatch_discards, 2);
}

fn entry(id: u64, x: f64, y: f64, z: f64) -> SpatialEntry {
    SpatialEntry { id: SpatialId::Entity(EntityKey { id: EntityId(id), r#gen: EntityGen(2) }), position: Vec3d { x, y, z } }
}

#[test]
fn spatial_query_local_candidates_and_deterministic_ids() {
    let mut grid = SpatialCellGrid::new();
    let origin = Vec3d { x: 0.0, y: 0.0, z: 0.0 };
    let low = entry(2, -0.25, 0.0, 0.0);
    let high = entry(9, 0.25, 0.0, 0.0);
    let too_high = entry(1, 0.0, 0.75, 0.0);
    for e in [high, too_high, low] { grid.insert(e).expect("index"); }
    let player = SpatialEntry { id: SpatialId::Player(PlayerId(3)), position: origin };
    grid.insert(player).expect("player");
    let expected = vec![player.id, low.id, high.id];
    for scale in [10u32, 100, 1000] {
        for i in 0..scale {
            let id = 1000 + u64::from(i) + u64::from(scale) * 10_000;
            grid.insert(entry(id, 1000.0 + f64::from(i) * 16.0, 0.0, 1000.0)).expect("distant");
        }
        let result = grid.query_radius(origin, 0.5).expect("query");
        assert_eq!(result.examined_entries, 4);
        assert_eq!(result.visited_buckets, 2);
        assert_eq!(result.entries.iter().map(|e| e.id).collect::<Vec<_>>(), expected);
    }
    let moved = Vec3d { x: 128.0, y: 0.0, z: 0.0 };
    grid.relocate(high, moved).expect("cross-cell move");
    let close = grid.query_radius(origin, 0.5).expect("query");
    assert_eq!(close.entries.iter().map(|e| e.id).collect::<Vec<_>>(), vec![player.id, low.id]);
    let visible = grid.query_radius(origin, 128.0).expect("visibility");
    assert!(visible.entries.iter().any(|e| e.id == high.id));
    assert_eq!(visible.examined_entries, 4);
}
