#![cfg(unix)]

#[cfg(test)]
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[cfg(test)]
use arrow_game::{
    item::ItemStack,
    types::{GameMode, ItemId, Rotation, SaveGen, Vec3d},
};
#[cfg(test)]
use arrow_world::{
    arw::{
        v2::ZlibCompressor,
        wal::{DirectorySync, StdDirectorySync, WalError, WalResult, WalSchemaBinding},
    },
    types::DATA_VERSION_26_3,
};
#[cfg(test)]
use uuid::Uuid;

#[cfg(test)]
use super::{
    CoupledSaveOp, PERSIST_SCHEMA_VERSION, PersistCommand, PersistError, PersistEvent,
    PersistHandle, PersistKey, PersistRecord, PlayerSaveRecord, ShutdownReport,
    region_store::ArwV2RegionStore,
};
#[cfg(test)]
use crate::official::OfficialData;

#[cfg(test)]
const WAIT: Duration = Duration::from_secs(10);

#[cfg(test)]
struct TestRoot(PathBuf);

#[cfg(test)]
impl TestRoot {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("arrow-player-atomic-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

#[cfg(test)]
impl Drop for TestRoot {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("player atomic scratch cleanup: {error}");
        }
    }
}

#[cfg(test)]
fn record(uuid: Uuid, item: ItemId, generation: u64, count: u16) -> PlayerSaveRecord {
    PlayerSaveRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        uuid,
        save_gen: SaveGen(generation),
        pos: Vec3d::new(0.5, 65.0, 0.5),
        rot: Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
        gamemode: GameMode::Survival,
        allow_flight: false,
        flying: false,
        held_slot: 0,
        slots: BTreeMap::from([(0, ItemStack::new(item, count))]),
        effects: Vec::new(),
        cursor_item: None,
    }
}

#[cfg(test)]
fn failure_report(handle: &mut PersistHandle) -> ShutdownReport {
    let Err(PersistError::ShutdownFailed(report)) = handle.shutdown_and_drain(WAIT) else {
        panic!("failed snapshot must not have a clean drain");
    };
    let m = report.metrics;
    assert_eq!((m.accepted, m.completed, m.written, m.failed), (1, 1, 0, 1));
    assert_eq!(
        (
            m.pending_commands,
            m.pending_saves,
            m.unresolved_failed_saves
        ),
        (0, 0, 1)
    );
    assert_eq!(report.events.len(), 1);
    *report
}

#[cfg(test)]
fn read_disk(path: &Path) -> PlayerSaveRecord {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

// R2 boundary: this test-only flag carries observed directory barrier entry
// from the real disk worker back to the test. No game/engine state is shared.
#[cfg(test)]
struct FailAfterRename {
    target: PathBuf,
    desired: PlayerSaveRecord,
    saw_new: Arc<AtomicBool>,
}

#[cfg(test)]
impl DirectorySync for FailAfterRename {
    fn sync_dir(&self, dir: &Path) -> WalResult<()> {
        if self.target.parent() == Some(dir)
            && fs::read(&self.target)
                .ok()
                .and_then(|b| serde_json::from_slice::<PlayerSaveRecord>(&b).ok())
                .is_some_and(|r| r == self.desired)
        {
            // The actual file rename installed the exact new bytes; refuse
            // the requested parent durability barrier, not a different sync.
            self.saw_new.store(true, Ordering::SeqCst);
            return Err(WalError::Io(std::io::Error::other(
                "injected player directory sync failure",
            )));
        }
        StdDirectorySync.sync_dir(dir)
    }
}

#[cfg(test)]
fn open_coupled(
    root: &Path,
    official: Arc<OfficialData>,
    sync: Arc<dyn DirectorySync>,
) -> PersistHandle {
    let schema = WalSchemaBinding {
        data_version: u32::try_from(DATA_VERSION_26_3).unwrap(),
        palette_hash: official.blocks_report_sha256(),
    };
    let codec = Arc::new(
        ArwV2RegionStore::new(official, schema, Arc::new(ZlibCompressor::default())).unwrap(),
    );
    // Actual player-only WAL owner, no region operations and no fake validator.
    PersistHandle::open_with_wal_codec(root, 4, schema, codec, sync, BTreeMap::new()).unwrap()
}

/// Partial PLAYERDATA_ATOMIC evidence: temporary-file creation and post-rename
/// directory sync only. Mid-write, file fsync and rename failure injection are
/// not covered because the production boundary has no deterministic seam.
#[cfg(test)]
#[test]
fn playerdata_atomic_temp_and_dir_sync_fail_without_ack() {
    let official = Arc::new(
        OfficialData::load_from_env_or_root(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .unwrap(),
    );
    let root = TestRoot::new();
    let uuid = Uuid::new_v4();
    let item = official.item_by_name("minecraft:stone").unwrap();
    let old = record(uuid, item, 1, 3);
    let new = record(uuid, item, 2, 11);
    let key = PersistKey::Player(uuid);
    let path = key.path(&root.0);
    let mut initial = PersistHandle::start(&root.0, 4).unwrap();
    initial
        .try_submit(PersistCommand::SavePlayer(old.clone()))
        .unwrap();
    let ok = initial.shutdown_and_drain(WAIT).unwrap();
    assert!(matches!(ok.events.as_slice(),
        [PersistEvent::Saved { key: actual, generation: SaveGen(1) }] if *actual == key));
    assert_eq!(read_disk(&path), old);
    drop(initial);

    // Real temporary-file open failure, before any rename. Do not pretend
    // this exercises a mid-write, file fsync or rename failure.
    let temp = path.with_extension("json.tmp");
    fs::create_dir(&temp).unwrap();
    let mut failing = PersistHandle::start(&root.0, 4).unwrap();
    failing
        .try_submit(PersistCommand::SavePlayer(new.clone()))
        .unwrap();
    let report = failure_report(&mut failing);
    assert!(matches!(report.events.as_slice(),
        [PersistEvent::Failed { command: PersistCommand::SavePlayer(want),
            error: PersistError::Io { .. } }] if want == &new));
    assert_eq!(read_disk(&path), old);
    drop(failing);
    fs::remove_dir(&temp).unwrap();

    // Now exercise the actual coupled player's renamed-file durability
    // barrier. The real journal retains intent on error; no CoupledSaved ACK.
    let saw_new = Arc::new(AtomicBool::new(false));
    let seam = Arc::new(FailAfterRename {
        target: path.clone(),
        desired: new.clone(),
        saw_new: Arc::clone(&saw_new),
    });
    let mut failing = open_coupled(&root.0, Arc::clone(&official), seam);
    failing
        .try_submit(PersistCommand::SaveCoupled {
            tx_id: 7,
            ops: vec![CoupledSaveOp::Player(new.clone())],
        })
        .unwrap();
    let report = failure_report(&mut failing);
    assert!(saw_new.load(Ordering::SeqCst));
    assert!(matches!(report.events.as_slice(),
        [PersistEvent::Failed { command: PersistCommand::SaveCoupled {
            tx_id: 7, ops }, error: PersistError::JournalUncertain }]
                if matches!(ops.as_slice(), [CoupledSaveOp::Player(want)] if want == &new)));
    assert_eq!(read_disk(&path), new);
    drop(failing);

    // Reopen with the real directory barrier: actual durable intent recovery
    // exposes the complete new image, not a fabricated acknowledgement.
    let mut recovered = open_coupled(&root.0, official, Arc::new(StdDirectorySync));
    recovered
        .try_submit(PersistCommand::Load(key.clone()))
        .unwrap();
    let report = recovered.shutdown_and_drain(WAIT).unwrap();
    assert_eq!(
        (
            report.metrics.failed,
            report.metrics.unresolved_failed_saves
        ),
        (0, 0)
    );
    assert!(matches!(report.events.as_slice(),
        [PersistEvent::Loaded { key: actual, record: Some(PersistRecord::Player(saved)) }]
            if *actual == key && saved == &new));
}

#[cfg(test)]
fn refused_save(root: &Path, new: &PlayerSaveRecord) {
    let mut failing = PersistHandle::start(root, 4).unwrap();
    failing
        .try_submit(PersistCommand::SavePlayer(new.clone()))
        .unwrap();
    let report = failure_report(&mut failing);
    assert!(matches!(report.events.as_slice(),
        [PersistEvent::Failed { command: PersistCommand::SavePlayer(want),
            error: PersistError::Io { .. } | PersistError::Json { .. } }] if want == new));
}

#[cfg(test)]
fn load(root: &Path, key: &PersistKey) -> PlayerSaveRecord {
    let mut handle = PersistHandle::start(root, 4).unwrap();
    handle
        .try_submit(PersistCommand::Load(key.clone()))
        .unwrap();
    let mut report = handle.shutdown_and_drain(WAIT).unwrap();
    match report.events.pop() {
        Some(PersistEvent::Loaded {
            record: Some(PersistRecord::Player(saved)),
            ..
        }) if report.events.is_empty() => saved,
        other => panic!("expected one loaded player: {other:?}"),
    }
}

/// The failure and crash points the test above leaves open. The kernel itself
/// refuses writing to /dev/full and fsync on /dev/null. A process killed before
/// the rename leaves a partial or a complete temporary file; neither may ever
/// be loaded. An error from rename itself is not injected (that needs root),
/// but it leaves the same files as the complete-temporary case.
#[cfg(target_os = "linux")]
#[cfg(test)]
#[test]
fn playerdata_atomic_write_and_sync_failures_and_crash_leftovers_keep_old_image() {
    let root = TestRoot::new();
    let uuid = Uuid::new_v4();
    let old = record(uuid, ItemId(1), 1, 3);
    let new = record(uuid, ItemId(1), 2, 11);
    let key = PersistKey::Player(uuid);
    let path = key.path(&root.0);
    let temp = path.with_extension("json.tmp");
    let save = |record: &PlayerSaveRecord| {
        let mut handle = PersistHandle::start(&root.0, 4).unwrap();
        handle
            .try_submit(PersistCommand::SavePlayer(record.clone()))
            .unwrap();
        handle.shutdown_and_drain(WAIT).unwrap();
    };
    save(&old);
    assert_eq!(read_disk(&path), old);

    for device in ["/dev/full", "/dev/null"] {
        std::os::unix::fs::symlink(device, &temp).unwrap();
        refused_save(&root.0, &new);
        // Still the link: the refused temporary file was never renamed.
        assert_eq!(fs::read_link(&temp).unwrap(), Path::new(device));
        assert!(fs::symlink_metadata(&path).unwrap().is_file());
        assert_eq!(read_disk(&path), old, "{device}");
        fs::remove_file(&temp).unwrap();
    }

    let complete = serde_json::to_vec(&new).unwrap();
    for leftover in [&complete[..complete.len() / 2], &complete[..]] {
        fs::write(&temp, leftover).unwrap();
        assert_eq!(load(&root.0, &key), old, "unrenamed bytes are not a save");
        assert_eq!(read_disk(&path), old);
    }

    // A leftover temporary file does not block the next save.
    save(&new);
    assert_eq!(load(&root.0, &key), new);
    assert!(!temp.exists());
}

/// The real single-key worker caches an established generation. Keeping that
/// same worker alive lets the second command reach rename instead of failing
/// the first-write disk read against a directory (worker.rs:792-801).
#[cfg(test)]
#[test]
fn playerdata_atomic_target_rename_failure_preserves_unacknowledged_owner() {
    let root = TestRoot::new();
    let uuid = Uuid::new_v4();
    let old = record(uuid, ItemId(1), 1, 3);
    let new = record(uuid, ItemId(1), 2, 11);
    let key = PersistKey::Player(uuid);
    let path = key.path(&root.0);
    let temp = path.with_extension("json.tmp");
    let backup = path.with_extension("json.prior");
    let mut handle = PersistHandle::start(&root.0, 4).unwrap();
    handle
        .try_submit(PersistCommand::SavePlayer(old.clone()))
        .unwrap();
    let start = std::time::Instant::now();
    let saved = loop {
        if let Some(event) = handle.poll_event().unwrap() {
            break event;
        }
        assert!(start.elapsed() < WAIT, "actual initial save deadline");
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(
        matches!(saved, PersistEvent::Saved { key: actual, generation: SaveGen(1) }
        if actual == key)
    );
    assert_eq!(read_disk(&path), old);
    assert!(!temp.exists());

    // Only this scratch fixture is altered. Preserve the actual prior image,
    // then install a nonempty directory at its original target pathname.
    fs::rename(&path, &backup).unwrap();
    fs::create_dir(&path).unwrap();
    let marker = path.join("directory-marker");
    fs::write(&marker, b"rename target directory").unwrap();

    // The real worker already knows this key; it does not read the directory
    // first. The atomic writer makes/syncs the complete temp and the kernel
    // rejects renaming a regular file onto a directory (format.rs:715).
    handle
        .try_submit(PersistCommand::SavePlayer(new.clone()))
        .unwrap();
    let Err(PersistError::ShutdownFailed(report)) = handle.shutdown_and_drain(WAIT) else {
        panic!("failed rename must not acknowledge the replacement");
    };
    let m = report.metrics;
    assert_eq!((m.accepted, m.completed, m.written, m.failed), (2, 2, 1, 1));
    assert_eq!(
        (
            m.pending_commands,
            m.pending_saves,
            m.unresolved_failed_saves
        ),
        (0, 0, 1)
    );
    assert!(matches!(report.events.as_slice(),
        [PersistEvent::Failed {
            command: PersistCommand::SavePlayer(want),
            error: PersistError::Io { path: failed, source },
        }] if want == &new && failed == &path
            && source.kind() == std::io::ErrorKind::IsADirectory));
    assert!(fs::symlink_metadata(&temp).unwrap().is_file());
    assert_eq!(read_disk(&temp), new);
    assert_eq!(read_disk(&backup), old);
    assert_eq!(fs::read(&marker).unwrap(), b"rename target directory");
    assert!(fs::symlink_metadata(&path).unwrap().is_dir());
    drop(handle);

    fs::remove_file(marker).unwrap();
    fs::remove_dir(&path).unwrap();
    fs::rename(&backup, &path).unwrap();
    assert_eq!(load(&root.0, &key), old);
    assert_eq!(read_disk(&temp), new);
    // Actual next save recovers the intended image, replacing the leftover
    // temp only after success. This is a rename failure, not a process kill.
    let mut retry = PersistHandle::start(&root.0, 4).unwrap();
    retry
        .try_submit(PersistCommand::SavePlayer(new.clone()))
        .unwrap();
    let report = retry.shutdown_and_drain(WAIT).unwrap();
    assert!(matches!(report.events.as_slice(),
        [PersistEvent::Saved { key: actual, generation: SaveGen(2) }] if actual == &key));
    assert_eq!(load(&root.0, &key), new);
    assert!(!temp.exists());
}
