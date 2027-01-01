use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::Arc;

use arrow_game::change::{
    ActualCommitWork, BackendOutcome, CommitMint, CommitOutcome, MutationCause, PlannedTxBuilder,
    PreEventDecision, Precondition, PreconditionVerifier, PreparedTx, Reject, RejectCode,
    ReservationRequest, Reservations, StateOp, TransactionBackend,
};

use super::*;
use arrow_game::types::{
    BlockEntityGen, BlockPos, BlockRead, BlockStateId, ChunkPos, EntityGen, EntityId, EntityKey,
    PlayerId, Rotation, SaveGen, Vec3d,
};

fn origin() -> ChunkPos {
    ChunkPos { x: 0, z: 0 }
}

fn section_pos(index: usize) -> BlockPos {
    BlockPos {
        x: (index % 16) as i32,
        y: -64 + (index / 256) as i32,
        z: ((index / 16) % 16) as i32,
    }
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

/// Structural world-owner test adapter. The real PreparedTx supplies the
/// sealed mint; each operation reaches actual WorldState and its real index.
/// The fixture owns its reserved slots and optional player-index preimage;
/// it does not pretend to be production player/network/neighbor publication.
struct TestWorldCommitBackend<'a> {
    world: &'a mut WorldState,
    dispositions: BTreeMap<BlockPos, Option<BlockEntityData>>,
    actor: Option<SpatialEntry>,
    reservation: Option<(ReservationRequest, Vec<Option<BlockPos>>)>,
    change: Option<StagedWorldChange>,
}

impl TestWorldCommitBackend<'_> {
    fn run(
        world: &mut WorldState,
        ops: Vec<StateOp>,
        dispositions: BTreeMap<BlockPos, Option<BlockEntityData>>,
        actor: Option<SpatialEntry>,
    ) -> StagedWorldChange {
        let mut plan = PlannedTxBuilder::new(MutationCause::Tick);
        for op in ops {
            if let StateOp::SetBlock { pos, .. } = &op {
                let expected = world
                    .block_state(*pos)
                    .expect("loaded transaction preimage");
                plan.require(Precondition::BlockStateIs {
                    pos: *pos,
                    expected,
                });
                if let Some(entity) = world
                    .chunk(pos.chunk_pos())
                    .and_then(|chunk| chunk.block_entities().get(&pos.local_pos()?))
                {
                    plan.require(Precondition::BlockEntityGenIs {
                        pos: *pos,
                        expected: entity.r#gen,
                    });
                }
            }
            plan.push(op).expect("valid test owner operation");
        }
        let mut backend = TestWorldCommitBackend {
            world,
            dispositions,
            actor,
            reservation: None,
            change: None,
        };
        let approved = plan
            .build()
            .approve(PreEventDecision::Continue)
            .expect("approved");
        let validated = approved.validate(&backend).expect("actual preimages");
        let request = validated.reservation_request();
        let prepared = validated
            .prepare_with(&mut backend)
            .expect("actual reservation");
        let result = prepared.commit(&mut backend);
        match result {
            CommitOutcome::Applied(receipt) => {
                // The real transaction owns these neighbor jobs. This
                // structural test observes them; it never claims dispatch.
                assert_eq!(
                    receipt.into_post_commit().neighbor_updates.len(),
                    request.neighbor_slots
                );
            }
            CommitOutcome::Unchanged(_) => {}
            other => panic!("expected actual world apply or unchanged, got {other:?}"),
        }
        assert!(backend.reservation.is_none());
        backend.change.expect("world owner performed minted commit")
    }
}

impl PreconditionVerifier for TestWorldCommitBackend<'_> {
    fn matches(&self, condition: &Precondition) -> bool {
        match condition {
            Precondition::BlockStateIs { pos, expected } => {
                self.world.block_state(*pos) == Some(*expected)
            }
            Precondition::BlockEntityGenIs { pos, expected } => self
                .world
                .chunk(pos.chunk_pos())
                .and_then(|chunk| chunk.block_entities().get(&pos.local_pos()?))
                .is_some_and(|entity| entity.r#gen == *expected),
            _ => false,
        }
    }
}

impl TransactionBackend for TestWorldCommitBackend<'_> {
    fn reserve(&mut self, request: ReservationRequest) -> Result<Reservations, Reject> {
        if self.reservation.is_some() || request.drop_slots != 0 {
            return Err(Reject::new(
                RejectCode::ReservationFailed,
                "fixture cannot reserve that grant",
                None,
            ));
        }
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(request.neighbor_slots)
            .map_err(|error| Reject::new(RejectCode::ReservationFailed, error.to_string(), None))?;
        slots.resize(request.neighbor_slots, None);
        self.reservation = Some((request, slots));
        Ok(Reservations::new(request, 1))
    }

    fn release(&mut self, reservation: Reservations) {
        assert_eq!(reservation.ticket(), 1);
        let (request, slots) = self.reservation.take().expect("specific grant");
        assert_eq!(request, reservation.request());
        assert_eq!(slots.len(), request.neighbor_slots);
    }

    fn apply(&mut self, tx: &PreparedTx, mint: &CommitMint) -> BackendOutcome {
        let Some((request, slots)) = self.reservation.as_mut() else {
            return BackendOutcome::Rejected(Reject::new(
                RejectCode::ReservationFailed,
                "grant absent",
                None,
            ));
        };
        if *request != tx.reservations().request() || tx.reservations().ticket() != 1 {
            return BackendOutcome::Rejected(Reject::new(
                RejectCode::ReservationFailed,
                "grant mismatch",
                None,
            ));
        }
        let mut sources = std::collections::BTreeSet::new();
        for op in tx.operations() {
            if let StateOp::SetBlock { pos, .. } = op {
                sources.insert(*pos);
            }
        }
        if sources.len() != slots.len()
            || self.dispositions.keys().any(|pos| !sources.contains(pos))
        {
            return BackendOutcome::Rejected(Reject::new(
                RejectCode::RuleViolation,
                "fixture disposition/reservation outside block plan",
                None,
            ));
        }
        for (slot, pos) in slots.iter_mut().zip(sources) {
            *slot = Some(pos);
        }

        let mut stage = self.world.stage_tick();
        let mut actor = self.actor;
        let original = actor.map(|entry| entry.position);
        for op in tx.operations() {
            let result = match op {
                StateOp::SetBlock { pos, state } => stage.set_block(*pos, *state).and_then(|()| {
                    if let Some(data) = self.dispositions.get(pos) {
                        stage.set_block_entity(*pos, data.clone())
                    } else {
                        Ok(())
                    }
                }),
                StateOp::SetPlayerPosition {
                    player, position, ..
                } => {
                    // Fixture owns a single explicit initial index preimage;
                    // its actual indexed relocation, not live player gameplay,
                    // is what the structural test observes.
                    match actor {
                        Some(from) if from.id == SpatialId::Player(*player) => {
                            let result = stage.stage_spatial_change(SpatialChange::Relocate {
                                from,
                                to: *position,
                            });
                            if result.is_ok() {
                                actor = Some(SpatialEntry {
                                    position: *position,
                                    ..from
                                });
                            }
                            result
                        }
                        _ => Err(WorldError::Spatial(SpatialError::MissingOrStaleEntry)),
                    }
                }
                _ => {
                    return BackendOutcome::Rejected(Reject::new(
                        RejectCode::RuleViolation,
                        "unsupported fixture owner operation",
                        None,
                    ));
                }
            };
            if let Err(error) = result {
                return BackendOutcome::Rejected(Reject::new(
                    RejectCode::BackendRejected,
                    format!("{error:?}"),
                    None,
                ));
            }
        }
        let prepared = match stage.prepare() {
            Ok(value) => value,
            Err(error) => {
                return BackendOutcome::Rejected(Reject::new(
                    RejectCode::BackendRejected,
                    format!("{error:?}"),
                    None,
                ));
            }
        };
        let change = prepared.commit(mint);
        let index_changed = actor.map(|entry| entry.position) != original;
        self.actor = actor;
        let changed =
            change.blocks_changed != 0 || change.block_entities_changed != 0 || index_changed;
        self.change = Some(change);
        if changed {
            BackendOutcome::Applied(ActualCommitWork::default())
        } else {
            BackendOutcome::Unchanged
        }
    }
}

#[test]
fn thousand_same_section_edits_clone_at_most_once() {
    let mut world = WorldState::new(2);
    world
        .insert_chunk(origin(), Chunk::filled(BlockStateId::AIR))
        .expect("load");
    let old = match world.request_background(origin(), BackgroundKind::Encode) {
        BackgroundRequest::Started(job) => job,
        other => panic!("expected snapshot, got {other:?}"),
    };
    let old_section = Arc::clone(&world.chunk(origin()).expect("loaded").sections[0]);
    let unchanged = Arc::clone(&world.chunk(origin()).expect("loaded").sections[1]);
    let before = world.revision();
    world.begin_tick();
    let ops = (0..1000)
        .map(|i| StateOp::SetBlock {
            pos: section_pos(i),
            state: BlockStateId(23),
        })
        .collect();
    let change = TestWorldCommitBackend::run(&mut world, ops, BTreeMap::new(), None);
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
        assert_eq!(
            snapshot.section(0).expect("old section").get(i),
            BlockStateId::AIR
        );
    }
    assert_eq!(
        world.block_state(section_pos(1000)),
        Some(BlockStateId::AIR)
    );
    assert_eq!(
        world.finish_background(*old).expect("own encode job"),
        BackgroundCompletion::Completed {
            current: false,
            refresh_required: true
        }
    );
    drop(old_section);
    world.begin_tick();
    assert_eq!(world.metrics().stale_arc_snapshots, 0);
    let rev = world.revision();
    let repeated = TestWorldCommitBackend::run(
        &mut world,
        vec![StateOp::SetBlock {
            pos: section_pos(0),
            state: BlockStateId(23),
        }],
        BTreeMap::new(),
        None,
    );
    assert_eq!(repeated.blocks_changed, 0);
    assert_eq!(world.revision(), rev);
    assert_eq!(world.metrics().sections_cloned_tick, 0);
}

#[test]
fn dropped_or_failed_stager_preserves_blocks_and_revisions() {
    let mut world = WorldState::new(2);
    world
        .insert_chunk(origin(), Chunk::filled(BlockStateId::AIR))
        .expect("load");
    let rev = world.revision();
    let chunk_rev = world.chunk(origin()).expect("loaded").revision();
    let mut stage = world.stage_tick();
    stage
        .set_block(section_pos(0), BlockStateId(44))
        .expect("stage");
    drop(stage);
    assert_eq!(world.block_state(section_pos(0)), Some(BlockStateId::AIR));
    assert_eq!(world.revision(), rev);
    assert_eq!(world.chunk(origin()).expect("loaded").revision(), chunk_rev);
    assert_eq!(world.metrics().blocks_changed_tick, 0);
    let mut stage = world.stage_tick();
    stage
        .set_block(section_pos(0), BlockStateId(44))
        .expect("stage");
    assert_eq!(
        stage.set_block(BlockPos { x: 16, y: 0, z: 0 }, BlockStateId(44)),
        Err(WorldError::UnloadedChunk)
    );
    assert!(matches!(stage.prepare(), Err(WorldError::UnloadedChunk)));
    assert_eq!(world.block_state(section_pos(0)), Some(BlockStateId::AIR));
    assert_eq!(world.block_state(BlockPos { x: 16, y: 0, z: 0 }), None);
    assert_eq!(world.revision(), rev);

    let pos = section_pos(0);
    let data = BlockEntityData::new("test:storage".into(), BlockEntityGen(1), Default::default());
    let change = TestWorldCommitBackend::run(
        &mut world,
        vec![StateOp::SetBlock {
            pos,
            state: BlockStateId(44),
        }],
        BTreeMap::from([(pos, Some(data.clone()))]),
        None,
    );
    assert_eq!(change.block_entities_changed, 1);
    let rev = world.revision();
    let mut stage = world.stage_tick();
    stage
        .set_block(pos, BlockStateId::AIR)
        .expect("stage block");
    assert!(matches!(
        stage.prepare(),
        Err(WorldError::MissingBlockEntityDisposition)
    ));
    assert_eq!(world.block_state(pos), Some(BlockStateId(44)));
    assert_eq!(
        world
            .chunk(origin())
            .expect("loaded")
            .block_entities()
            .get(&pos.local_pos().expect("valid local")),
        Some(&data)
    );
    assert_eq!(world.revision(), rev);
}

#[test]
fn neighbor_revision_rejects_stale_light_and_coalesces() {
    let mut world = WorldState::new(1);
    for z in -1..=1 {
        for x in -1..=1 {
            world
                .insert_chunk(ChunkPos { x, z }, Chunk::filled(BlockStateId::AIR))
                .expect("load");
        }
    }
    let old = lighting_job(&mut world);
    assert_eq!(old.snapshots().len(), 9);

    // Equal numeric ticket fields in two independently loaded worlds must
    // not authorize consuming the other world's dispatch or light image.
    let mut other_world = WorldState::new(1);
    for z in -1..=1 {
        for x in -1..=1 {
            other_world
                .insert_chunk(ChunkPos { x, z }, Chunk::filled(BlockStateId::AIR))
                .expect("load other world");
        }
    }
    let other = lighting_job(&mut other_world);
    assert_eq!(
        old.ticket(),
        other.ticket(),
        "numeric fields intentionally collide"
    );
    let old = other_world
        .finish_lighting(*old, lighting_image(0x12))
        .expect_err("wrong world");
    let old = other_world
        .finish_background(*old)
        .expect_err("wrong world");
    let old = other_world.abort_background(*old).expect_err("wrong world");
    assert_eq!(other_world.metrics().pending_bg_jobs, 1);
    assert_eq!(world.metrics().pending_bg_jobs, 1);
    assert_eq!(other_world.metrics().revision_mismatch_discards, 0);
    assert!(other_world.light(origin()).is_none());
    assert!(world.light(origin()).is_none());
    assert_eq!(
        other_world
            .finish_lighting(*other, lighting_image(0x11))
            .expect("other world's own job"),
        BackgroundCompletion::LightAccepted {
            refresh_required: false
        }
    );
    assert_eq!(
        other_world.light(origin()).expect("other light").0[0][0],
        0x11
    );

    assert!(matches!(
        world.request_background(origin(), BackgroundKind::Lighting),
        BackgroundRequest::Coalesced
    ));
    assert_eq!(world.metrics().pending_bg_jobs, 1);
    assert!(matches!(
        world.request_background(origin(), BackgroundKind::Save),
        BackgroundRequest::AtCapacity
    ));
    let neighbor = BlockPos {
        x: 16,
        y: -64,
        z: 16,
    };
    let change = TestWorldCommitBackend::run(
        &mut world,
        vec![StateOp::SetBlock {
            pos: neighbor,
            state: BlockStateId(34),
        }],
        BTreeMap::new(),
        None,
    );
    assert_eq!(change.blocks_changed, 1);
    assert_eq!(world.metrics().stale_arc_snapshots, 1);
    assert!(matches!(
        world.request_background(origin(), BackgroundKind::Lighting),
        BackgroundRequest::Coalesced
    ));
    assert_eq!(world.metrics().pending_bg_jobs, 2);
    assert_eq!(
        world
            .finish_lighting(*old, lighting_image(0x33))
            .expect("own stale job"),
        BackgroundCompletion::LightDiscarded {
            refresh_required: true
        }
    );
    assert_eq!(world.metrics().revision_mismatch_discards, 1);
    assert_eq!(world.metrics().stale_arc_snapshots, 0);
    assert_eq!(world.metrics().pending_bg_jobs, 0);
    assert!(world.light(origin()).is_none());

    let fresh = lighting_job(&mut world);
    assert_eq!(
        world
            .finish_lighting(*fresh, lighting_image(0x77))
            .expect("own current job"),
        BackgroundCompletion::LightAccepted {
            refresh_required: false
        }
    );
    let (sky, block) = world.light(origin()).expect("current light");
    assert_eq!(sky[0][0], 0x77);
    assert_eq!(block[0][0], 0x77);
    let fresh = lighting_job(&mut world);
    let adjacent = ChunkPos { x: -1, z: 0 };
    world.remove_chunk(adjacent).expect("unload");
    world
        .insert_chunk(adjacent, Chunk::filled(BlockStateId::AIR))
        .expect("reload");
    assert!(world.light(origin()).is_none());
    assert_eq!(
        world
            .finish_lighting(*fresh, lighting_image(0x55))
            .expect("own stale job"),
        BackgroundCompletion::LightDiscarded {
            refresh_required: true
        }
    );
    assert_eq!(world.metrics().revision_mismatch_discards, 2);
}

fn entry(id: u64, x: f64, y: f64, z: f64) -> SpatialEntry {
    SpatialEntry {
        id: SpatialId::Entity(EntityKey {
            id: EntityId(id),
            r#gen: EntityGen(2),
        }),
        position: Vec3d { x, y, z },
    }
}

#[test]
fn spatial_query_local_candidates_and_deterministic_ids() {
    let mut grid = SpatialCellGrid::new();
    let origin = Vec3d {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };
    let low = entry(2, -0.25, 0.0, 0.0);
    let high = entry(9, 0.25, 0.0, 0.0);
    let too_high = entry(1, 0.0, 0.75, 0.0);
    for e in [high, too_high, low] {
        grid.insert(e).expect("index");
    }
    let player = SpatialEntry {
        id: SpatialId::Player(PlayerId(3)),
        position: origin,
    };
    grid.insert(player).expect("player");
    let expected = vec![player.id, low.id, high.id];
    for scale in [10u32, 100, 1000] {
        for i in 0..scale {
            let id = 1000 + u64::from(i) + u64::from(scale) * 10_000;
            grid.insert(entry(id, 1000.0 + f64::from(i) * 16.0, 0.0, 1000.0))
                .expect("distant");
        }
        let result = grid.query_radius(origin, 0.5).expect("query");
        assert_eq!(result.examined_entries, 4);
        assert_eq!(result.visited_buckets, 2);
        assert_eq!(
            result.entries.iter().map(|e| e.id).collect::<Vec<_>>(),
            expected
        );
    }
    let moved = Vec3d {
        x: 128.0,
        y: 0.0,
        z: 0.0,
    };
    grid.relocate(high, moved).expect("cross-cell move");
    let close = grid.query_radius(origin, 0.5).expect("query");
    assert_eq!(
        close.entries.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![player.id, low.id]
    );
    let visible = grid.query_radius(origin, 128.0).expect("visibility");
    assert!(visible.entries.iter().any(|e| e.id == high.id));
    assert_eq!(visible.examined_entries, 4);
}

#[test]
fn world_stage_prepare_commit_and_drop_rollback() {
    let mut world = WorldState::new(4);
    world
        .insert_chunk(origin(), Chunk::filled(BlockStateId::AIR))
        .expect("load");
    let actor = SpatialEntry {
        id: SpatialId::Player(PlayerId(51)),
        position: Vec3d {
            x: 1.0,
            y: 65.0,
            z: 1.0,
        },
    };
    let destination = Vec3d {
        x: 32.0,
        y: 65.0,
        z: -32.0,
    };
    world
        .spatial_mut()
        .insert(actor)
        .expect("actual fixture admission");
    let before = world.revision();

    let mut stage = world.stage_tick();
    stage
        .set_block(section_pos(0), BlockStateId(23))
        .expect("stage block");
    stage
        .stage_spatial_change(SpatialChange::Relocate {
            from: actor,
            to: destination,
        })
        .expect("stage relocation");
    let prepared = stage.prepare().expect("validate both owners");
    drop(prepared);
    assert_eq!(world.block_state(section_pos(0)), Some(BlockStateId::AIR));
    assert_eq!(world.revision(), before);
    assert!(world.dirty_chunk_deltas().is_empty());
    assert_eq!(
        world
            .spatial()
            .query_radius(actor.position, 0.0)
            .expect("old position")
            .entries
            .len(),
        1
    );
    assert!(
        world
            .spatial()
            .query_radius(destination, 0.0)
            .expect("unmoved")
            .entries
            .is_empty()
    );

    // A duplicate ID at a remote location must fail before any block or
    // spatial install. This is not detectable by a local radius-zero query.
    let mut stage = world.stage_tick();
    stage
        .set_block(section_pos(0), BlockStateId(23))
        .expect("stage block");
    stage
        .stage_spatial_change(SpatialChange::Insert(SpatialEntry {
            position: destination,
            ..actor
        }))
        .expect("stage request");
    assert!(matches!(
        stage.prepare(),
        Err(WorldError::Spatial(SpatialError::AlreadyIndexed))
    ));
    assert_eq!(world.block_state(section_pos(0)), Some(BlockStateId::AIR));
    assert!(world.dirty_chunk_deltas().is_empty());
    assert_eq!(world.revision(), before);

    let moved_again = Vec3d {
        x: 33.0,
        y: 70.0,
        z: -33.0,
    };
    let change = TestWorldCommitBackend::run(
        &mut world,
        vec![
            StateOp::SetBlock {
                pos: section_pos(0),
                state: BlockStateId(23),
            },
            StateOp::SetPlayerPosition {
                player: PlayerId(51),
                position: destination,
                rotation: Rotation {
                    yaw: 0.0,
                    pitch: 0.0,
                },
                on_ground: None,
            },
            StateOp::SetPlayerPosition {
                player: PlayerId(51),
                position: moved_again,
                rotation: Rotation {
                    yaw: 0.0,
                    pitch: 0.0,
                },
                on_ground: None,
            },
        ],
        BTreeMap::new(),
        Some(actor),
    );
    assert_eq!(change.blocks_changed, 1);
    assert_eq!(change.chunks_changed, 1);
    assert_eq!(world.block_state(section_pos(0)), Some(BlockStateId(23)));
    assert!(
        world
            .spatial()
            .query_radius(actor.position, 0.0)
            .expect("old position")
            .entries
            .is_empty()
    );
    assert!(
        world
            .spatial()
            .query_radius(destination, 0.0)
            .expect("intermediate position")
            .entries
            .is_empty()
    );
    let final_entries = world
        .spatial()
        .query_radius(moved_again, 0.0)
        .expect("committed position")
        .entries;
    assert_eq!(final_entries.len(), 1);
    assert_eq!(final_entries[0].id, actor.id);
    assert_eq!(final_entries[0].position, moved_again);
    assert_eq!(
        world.dirty_chunk_deltas()[0].1[&section_pos(0).local_pos().expect("local")],
        BlockStateId(23)
    );
}

#[test]
fn world_incarnation_and_dirty_overlay_delta_roundtrip() {
    use crate::persist::{
        ChunkDeltaRecord, PERSIST_SCHEMA_VERSION, PersistCommand, PersistEvent, PersistHandle,
        PersistKey, PersistRecord, WorldDeltaRecord, WorldStorageKey,
    };
    use std::time::Duration;

    let mut allocator =
        WorldIncarnationAllocator::new(NonZeroU64::new(41).expect("nonzero fixture seed"));
    let mut original = allocator.create_world(2).expect("first incarnation");
    let mut restored = allocator.create_world(2).expect("next incarnation");
    assert_eq!(original.world_incarnation().expect("registered").get(), 41);
    assert_eq!(restored.world_incarnation().expect("registered").get(), 42);
    assert!(WorldState::new(1).world_incarnation().is_none());
    original
        .insert_chunk(origin(), Chunk::filled(BlockStateId::AIR))
        .expect("base");
    restored
        .insert_chunk(origin(), Chunk::filled(BlockStateId::AIR))
        .expect("base");

    TestWorldCommitBackend::run(
        &mut original,
        vec![
            StateOp::SetBlock {
                pos: section_pos(0),
                state: BlockStateId(23),
            },
            StateOp::SetBlock {
                pos: section_pos(1),
                state: BlockStateId(44),
            },
        ],
        BTreeMap::new(),
        None,
    );
    TestWorldCommitBackend::run(
        &mut original,
        vec![StateOp::SetBlock {
            pos: section_pos(0),
            state: BlockStateId::AIR,
        }],
        BTreeMap::new(),
        None,
    );
    let deltas = original.dirty_chunk_deltas();
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0].1.len(), 2);
    assert_eq!(
        deltas[0].1[&section_pos(0).local_pos().expect("local")],
        BlockStateId::AIR
    );
    assert_eq!(
        deltas[0].1[&section_pos(1).local_pos().expect("local")],
        BlockStateId(44)
    );
    let record = ChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk: origin(),
        save_gen: SaveGen(1),
        blocks: deltas[0].1.clone(),
    };

    // Real persistence worker write + restart/load, not fabricated disk bytes.
    let root = std::env::temp_dir().join(format!("arrow-world-stage-{}", uuid::Uuid::new_v4()));
    let key = WorldStorageKey::new("minecraft:overworld").expect("world key");
    let mut save = PersistHandle::start(&root, 4).expect("start persistence");
    save.try_submit(PersistCommand::SaveWorld {
        world: key.clone(),
        delta: WorldDeltaRecord::Chunk(record.clone()),
    })
    .expect("submit");
    let report = save
        .shutdown_and_drain(Duration::from_secs(10))
        .expect("durable save");
    assert!(report.events.iter().any(|event| matches!(event,PersistEvent::Saved{key:PersistKey::Chunk{chunk,..},generation} if *chunk==origin() && *generation==record.save_gen)));
    let mut load = PersistHandle::start(&root, 4).expect("restart persistence");
    load.try_submit(PersistCommand::Load(PersistKey::Chunk {
        world: key,
        chunk: origin(),
    }))
    .expect("load");
    let report = load
        .shutdown_and_drain(Duration::from_secs(10))
        .expect("drain load");
    let recovered = report
        .events
        .into_iter()
        .find_map(|event| match event {
            PersistEvent::Loaded {
                record: Some(PersistRecord::Chunk(record)),
                ..
            } => Some(record),
            _ => None,
        })
        .expect("real disk record");
    std::fs::remove_dir_all(&root).expect("remove own test directory");
    assert_eq!(recovered, record);
    restored
        .apply_chunk_delta(&recovered)
        .expect("startup restore");
    assert_eq!(restored.dirty_chunk_deltas(), deltas);
    assert_eq!(
        restored.block_state(section_pos(0)),
        Some(BlockStateId::AIR)
    );
    assert_eq!(restored.block_state(section_pos(1)), Some(BlockStateId(44)));
    assert_eq!(
        restored.apply_chunk_delta(&recovered),
        Err(WorldError::DuplicateChunkRestore)
    );
    restored.finish_startup_restore();
    assert_eq!(
        restored.apply_chunk_delta(&recovered),
        Err(WorldError::StartupRestoreClosed)
    );
}

#[test]
fn world_flat_courtyard_seeding_deterministic() {
    use flate2::read::GzDecoder;
    use sha2::{Digest, Sha256};
    use std::io::Read;
    use std::path::Path;
    let official = crate::official::OfficialData::load_from_env_or_root(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
    )
    .expect("pinned official assets must be available");
    // Capture hash is the verified R283 artifact on this exact merged basis.
    // Its transmitted registry entry order, not an alphabetical or guessed
    // biome constant, supplies the test's actual caller registry ID.
    let capture = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../abi/official_26_3_config_capture.json.gz"
    ));
    assert_eq!(
        hex::encode(Sha256::digest(capture)),
        "fc3ef04d8be26c25efd276a2eaba583b2c3e9d4a35a5c6130247a2f8b515caff"
    );
    let mut raw = Vec::new();
    GzDecoder::new(capture.as_slice())
        .read_to_end(&mut raw)
        .expect("capture gzip");
    assert_eq!(
        hex::encode(Sha256::digest(&raw)),
        "045b3e5dd9d205ef789b2956ae45d59c067e36910053f7188f1055a7613b3f5e"
    );
    let capture: serde_json::Value = serde_json::from_slice(&raw).expect("capture metadata");
    assert_eq!(capture["protocol_version"].as_u64(), Some(777));
    let entries = capture["registries"]
        .as_array()
        .expect("ordered registries")
        .iter()
        .find(|registry| registry["registry"] == "minecraft:worldgen/biome")
        .expect("actual captured biome registry")["entries"]
        .as_array()
        .expect("ordered biome names");
    let plains = u32::try_from(
        entries
            .iter()
            .position(|name| name == "minecraft:plains")
            .expect("captured plains"),
    )
    .expect("protocol registry id");

    let mut first = WorldState::new(4);
    let mut second = WorldState::new(4);
    assert_eq!(
        first
            .ensure_courtyard_chunks(&official, plains)
            .expect("actual courtyard"),
        9
    );
    assert_eq!(
        second
            .ensure_courtyard_chunks(&official, plains)
            .expect("actual courtyard"),
        9
    );
    assert_eq!(
        first
            .ensure_courtyard_chunks(&official, plains)
            .expect("idempotent ensure"),
        0
    );
    let target = BlockPos {
        x: 10,
        y: 64,
        z: 10,
    };
    assert_eq!(
        first.block_state(target),
        official.block_state_by_name("minecraft:stone_bricks")
    );
    for z in -1..=1 {
        for x in -1..=1 {
            let a = first.chunk(ChunkPos { x, z }).expect("first base");
            let b = second.chunk(ChunkPos { x, z }).expect("second base");
            assert_eq!(a.uniform_biome_registry_id(), Some(plains));
            assert_eq!(b.uniform_biome_registry_id(), Some(plains));
            for section in 0..SECTION_COUNT {
                assert_eq!(a.section(section), b.section(section));
            }
        }
    }
    let bedrock = official
        .block_state_by_name("minecraft:bedrock")
        .expect("official bedrock");
    let dirt = official
        .block_state_by_name("minecraft:dirt")
        .expect("official dirt");
    let grass = official
        .block_state_by_name("minecraft:grass_block")
        .expect("official grass block");
    let flat = ChunkPos { x: 4, z: 4 };
    let layers = [(1, bedrock), (2, dirt), (1, grass)];
    first
        .seed_flat_chunk(flat, &layers)
        .expect("explicit recipe");
    second.seed_flat_chunk(flat, &layers).expect("same recipe");
    let a = first.chunk(flat).expect("first flat");
    let b = second.chunk(flat).expect("second flat");
    for section in 0..SECTION_COUNT {
        assert_eq!(a.section(section), b.section(section));
    }
    assert_eq!(
        a.block_state(LocalPos::new(0, -64, 0).expect("valid")),
        Some(bedrock)
    );
    assert_eq!(
        a.block_state(LocalPos::new(0, -62, 0).expect("valid")),
        Some(dirt)
    );
    assert_eq!(
        a.block_state(LocalPos::new(0, -61, 0).expect("valid")),
        Some(grass)
    );
    assert_eq!(
        a.block_state(LocalPos::new(0, -60, 0).expect("valid")),
        Some(BlockStateId::AIR)
    );
    assert!(first.dirty_chunk_deltas().is_empty());
    assert!(second.dirty_chunk_deltas().is_empty());
    first.finish_startup_restore();
    assert_eq!(
        first.seed_flat_chunk(ChunkPos { x: 9, z: 9 }, &layers),
        Err(WorldError::StartupRestoreClosed)
    );
}

#[test]
fn furnace_internal_edits_preserve_neighbor_lighting_jobs() {
    let mut world = WorldState::new(4);
    let neighbor = ChunkPos::new(1, 0);
    for chunk in [origin(), neighbor] {
        world
            .insert_chunk(chunk, Chunk::filled(BlockStateId::AIR))
            .unwrap();
    }
    let pos = BlockPos::new(16, 64, 0);
    let mut furnace = BlockEntityData::with_container(
        "minecraft:furnace".into(),
        BlockEntityGen(1),
        Default::default(),
        arrow_game::item::SlotBox::new(3).unwrap(),
    );
    let install = |world: &mut WorldState, be| {
        TestWorldCommitBackend::run(
            world,
            vec![StateOp::SetBlock {
                pos,
                state: BlockStateId(44),
            }],
            BTreeMap::from([(pos, Some(be))]),
            None,
        )
    };
    install(&mut world, furnace.clone());
    let job = lighting_job(&mut world);
    let stamp = world.light_stamp(origin()).unwrap();
    let original = world.chunk(neighbor).unwrap().revision();
    world.take_wire_dirty();
    for ticks in (1..=200).rev() {
        furnace.nbt.insert(
            "lit_time_remaining",
            arrow_world::nbt::TypedNbtValue::Int(ticks),
        );
        assert_eq!(
            install(&mut world, furnace.clone()).block_entities_changed,
            1
        );
        assert_eq!(world.light_stamp(origin()), Some(stamp));
        assert!(world.take_wire_dirty().is_empty());
    }
    assert_ne!(world.chunk(neighbor).unwrap().revision(), original);
    assert_eq!(
        world.finish_lighting(*job, lighting_image(1)).unwrap(),
        BackgroundCompletion::LightAccepted {
            refresh_required: false
        }
    );
    assert_eq!(world.metrics().revision_mismatch_discards, 0);
    furnace.r#gen = BlockEntityGen(2);
    install(&mut world, furnace);
    assert_ne!(world.light_stamp(origin()), Some(stamp));
}
