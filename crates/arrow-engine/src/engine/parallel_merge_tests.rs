#[cfg(test)]
use std::{path::PathBuf, time::Duration};

#[cfg(test)]
use arrow_game::{
    change::{MutationCause, PlannedTxBuilder, Precondition, StateOp},
    types::{BlockPos, BlockStateId, ChunkPos},
};
#[cfg(test)]
use rayon::ThreadPoolBuilder;

#[cfg(test)]
use super::super::{ArrowEngine, packets::EventFreeHooks};
#[cfg(test)]
use crate::{
    config::EngineConfig,
    flow::{CommitExecutor, FlowOutcome, FlowRunner},
};

#[cfg(test)]
struct TestRoot(PathBuf);

#[cfg(test)]
impl TestRoot {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("arrow-parallel-merge-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        Self(root)
    }
}

#[cfg(test)]
impl Drop for TestRoot {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("parallel merge scratch cleanup: {error}");
        }
    }
}

#[cfg(test)]
fn edit_chunk(engine: &mut ArrowEngine, chunk: ChunkPos) {
    let pos = BlockPos::new(chunk.x * 16 + 8, 65, chunk.z * 16 + 8);
    let old = engine.world_block_state(pos).unwrap();
    let new = if old == BlockStateId::AIR {
        engine
            .official
            .block_state_by_name("minecraft:stone")
            .unwrap()
    } else {
        BlockStateId::AIR
    };
    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    plan.require(Precondition::BlockStateIs { pos, expected: old });
    plan.push(StateOp::SetBlock { pos, state: new }).unwrap();
    let mut hooks = EventFreeHooks::default();
    let mut executor = CommitExecutor::new_with_official(
        &mut engine.state.world,
        &mut engine.state.players,
        &mut engine.state.entities,
        &mut engine.state.shared,
        &mut engine.post_commit,
        &engine.official,
    );
    assert!(matches!(
        FlowRunner::run(&mut executor, Ok(plan.build()), &mut hooks),
        FlowOutcome::Applied(_)
    ));
    assert!(hooks.into_fault().is_none());
}

#[cfg(test)]
struct AcceptedFrames {
    order: Vec<ChunkPos>,
    bytes: Vec<Vec<u8>>,
}

#[cfg(test)]
async fn bake_with_threads(threads: usize) -> AcceptedFrames {
    let root = TestRoot::new();
    let config = EngineConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        offline_login: true,
        world_path: root.0.clone(),
        plugins_dir: root.0.join("plugins"),
        generated_dir: std::env::var_os("ARROW_OFFICIAL_GENERATED")
            .map(PathBuf::from)
            .expect("pinned official generated directory"),
        max_players: 4,
        view_distance: 2,
        ..EngineConfig::default()
    };
    let compression = config.network.compression_threshold;
    let mut engine = ArrowEngine::boot(config).await.unwrap();
    assert!(!engine.world_bakes.pending());
    // Test-only pool selection at the genuine owner boundary. No override
    // of bake_jobs, captured snapshots, ordering, receipt, or adoption logic.
    engine.world_bakes.pool = ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .unwrap();
    assert_eq!(engine.world_bakes.worker_thread_count() as usize, threads);

    let mut catalog = engine.state.world.loaded_chunk_positions();
    catalog.sort_unstable();
    assert!(catalog.len() > 2);
    assert!(catalog.iter().all(|&p| {
        engine
            .initial_chunks
            .frame_if_current(&engine.state.world, p, compression)
            .is_some()
    }));
    let first = catalog[0];
    let last = *catalog.last().unwrap();
    edit_chunk(&mut engine, first);
    edit_chunk(&mut engine, last);
    let expected: Vec<_> = catalog
        .into_iter()
        .filter(|&p| {
            engine
                .initial_chunks
                .frame_if_current(&engine.state.world, p, compression)
                .is_none()
        })
        .collect();
    assert!(expected.len() > 1 && expected.contains(&first) && expected.contains(&last));

    let before = engine
        .world_bakes
        .poll(&mut engine.state.world, &mut engine.initial_chunks)
        .unwrap();
    assert!(before.updated.is_empty() && before.isolated_chunks.is_empty());
    engine
        .world_bakes
        .request(
            &engine.official,
            &mut engine.state.world,
            &engine.initial_chunks,
            compression,
        )
        .unwrap();
    assert!(engine.world_bakes.pending());
    let finished = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let completion = engine
                .world_bakes
                .poll(&mut engine.state.world, &mut engine.initial_chunks)
                .unwrap();
            if !engine.world_bakes.pending() {
                return completion;
            }
            assert!(completion.updated.is_empty());
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("real lighting/encoder completion deadline");
    assert!(finished.isolated_chunks.is_empty());
    assert_eq!(
        finished.completed_lighting,
        u64::try_from(expected.len()).unwrap()
    );
    // Compare actual ordered adoption list, never sort the actual outputs.
    assert_eq!(finished.updated, expected);
    let bytes: Vec<_> = finished
        .updated
        .iter()
        .map(|&p| {
            engine
                .initial_chunks
                .frame_if_current(&engine.state.world, p, compression)
                .expect("actual accepted cache frame")
                .as_bytes()
                .to_vec()
        })
        .collect();
    assert!(bytes.iter().all(|b| !b.is_empty()));

    let stopped = engine.shutdown().await.unwrap();
    assert_eq!(stopped.persistence.metrics.pending_saves, 0);
    assert_eq!(stopped.persistence.metrics.unresolved_failed_saves, 0);
    assert_eq!(stopped.persistence.metrics.failed, 0);
    assert_eq!(stopped.closed_unsent_frames, 0);
    AcceptedFrames {
        order: finished.updated,
        bytes,
    }
}

#[cfg(test)]
#[tokio::test]
async fn tier2_world_wire_one_vs_many_workers_identical_order_and_bytes() {
    // Separate real engine owners; each run uses exactly one bounded pool.
    let serial = bake_with_threads(1).await;
    let parallel = bake_with_threads(4).await;
    assert!(serial.order.len() > 1);
    assert_eq!(serial.order, parallel.order);
    assert_eq!(serial.bytes, parallel.bytes);
}
