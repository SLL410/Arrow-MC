//! Single background writer; tick-side handles only exchange owned snapshots.

use std::{
    collections::{BTreeMap, btree_map::Entry},
    fs::{self, File, OpenOptions},
    num::NonZeroU64,
    path::{Path, PathBuf},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use arrow_game::types::{ChunkPos, SaveGen};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError, TrySendError, bounded, never, select};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use thiserror::Error;
use uuid::Uuid;

use super::format::{ChunkDeltaRecord, DropSaveRecord, PERSIST_SCHEMA_VERSION, PlayerSaveRecord, WorldDeltaRecord, WorldStorageKey};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PersistKey {
    Player(Uuid),
    Chunk { world: WorldStorageKey, chunk: ChunkPos },
    Drops { world: WorldStorageKey },
}

impl PersistKey {
    fn path(&self, root: &Path) -> PathBuf {
        match self {
            Self::Player(uuid) => root.join("players").join(format!("{uuid}.json")),
            Self::Chunk { world, chunk } => root
                .join("worlds")
                .join(world.directory_name())
                .join("chunks")
                .join(format!("{}_{}.json", chunk.x, chunk.z)),
            Self::Drops { world } => root
                .join("worlds")
                .join(world.directory_name())
                .join("drops.json"),
        }
    }
}

#[derive(Debug)]
pub enum PersistCommand {
    SavePlayer(PlayerSaveRecord),
    SaveWorld { world: WorldStorageKey, delta: WorldDeltaRecord },
    Load(PersistKey),
}

impl PersistCommand {
    fn is_save(&self) -> bool {
        !matches!(self, Self::Load(_))
    }

    fn save_info(&self) -> Option<(PersistKey, SaveGen)> {
        match self {
            Self::SavePlayer(player) => Some((PersistKey::Player(player.uuid), player.save_gen)),
            Self::SaveWorld { world, delta: WorldDeltaRecord::Chunk(record) } => Some((
                PersistKey::Chunk { world: world.clone(), chunk: record.chunk },
                record.save_gen,
            )),
            Self::SaveWorld { world, delta: WorldDeltaRecord::Drops(record) } => Some((
                PersistKey::Drops { world: world.clone() },
                record.save_gen,
            )),
            Self::Load(_) => None,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum PersistRecord {
    Player(PlayerSaveRecord),
    Chunk(ChunkDeltaRecord),
    Drops(DropSaveRecord),
}

impl PersistRecord {
    fn generation(&self) -> SaveGen {
        match self {
            Self::Player(r) => r.save_gen,
            Self::Chunk(r) => r.save_gen,
            Self::Drops(r) => r.save_gen,
        }
    }
}

#[derive(Debug)]
pub enum PersistEvent {
    Saved { key: PersistKey, generation: SaveGen },
    Stale { key: PersistKey, generation: SaveGen, newest_seen: SaveGen },
    Loaded { key: PersistKey, record: Option<PersistRecord> },
    /// Failed commands retain their snapshot so the owner can explicitly retry.
    Failed { command: PersistCommand, error: PersistError },
}

#[derive(Debug, Error)]
pub enum PersistError {
    #[error("persistence I/O at {path}: {source}")]
    Io { path: PathBuf, #[source] source: std::io::Error },
    #[error("persistence JSON at {path}: {source}")]
    Json { path: PathBuf, #[source] source: serde_json::Error },
    #[error("unsupported persistence schema {0}")]
    UnsupportedSchema(u32),
    #[error("invalid persistence record: {0}")]
    InvalidRecord(String),
    #[error("persistence queue capacity must be positive")]
    InvalidCapacity,
    #[error("could not start persistence thread: {0}")]
    ThreadStart(#[source] std::io::Error),
    #[error("persistence worker disconnected before all commands completed")]
    WorkerDisconnected,
    #[error("persistence worker panicked")]
    WorkerPanicked,
    #[error("shutdown drain timed out; retry shutdown to await remaining writes")]
    DrainTimeout,
    #[error("shutdown drain completed with failed commands")]
    ShutdownFailed(Box<ShutdownReport>),
    #[error("persistence shutdown was already finalized")]
    AlreadyShutdown,
}

#[derive(Debug, Error)]
pub enum SubmitError {
    #[error("persistence queue is full; the command was not accepted")]
    Full(Box<PersistCommand>),
    #[error("persistence queue is closed; the command was not accepted")]
    Closed(Box<PersistCommand>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PersistMetrics {
    pub accepted: u64,
    pub completed: u64,
    /// Accepted work that the tick owner has not yet received a completion for.
    pub pending_commands: usize,
    pub pending_saves: usize,
    pub written: u64,
    pub stale: u64,
    pub loaded: u64,
    pub failed: u64,
    pub unresolved_failed_saves: usize,
    pub queue_full: u64,
    pub queue_closed: u64,
}

#[derive(Debug)]
pub struct ShutdownReport {
    pub metrics: PersistMetrics,
    /// Events consumed by shutdown rather than by the normal tick poll.
    pub events: Vec<PersistEvent>,
}

enum StartupRequest {
    AllocateIncarnation(Sender<Result<NonZeroU64, PersistError>>),
    ListChunkDeltas(Sender<Result<Vec<ChunkDeltaRecord>, PersistError>>),
}

/// Sole producer/consumer handle for an exclusively owned storage root.
/// Startup queries wait for the sole disk worker before any tick submission.
/// No disk operations or blocking channel operations on the tick-side methods.
/// A full queue returns the exact command; the game owner retains pending work.
pub struct PersistHandle {
    commands: Option<Sender<PersistCommand>>,
    startup: Option<Sender<StartupRequest>>,
    events: Receiver<PersistEvent>,
    worker: Option<JoinHandle<()>>,
    metrics: PersistMetrics,
    drain_events: Vec<PersistEvent>,
    failed_saves: BTreeMap<PersistKey, SaveGen>,
}

impl PersistHandle {
    /// Start at server startup. The caller supplies an exclusive save root.
    pub fn start(root: impl Into<PathBuf>, capacity: usize) -> Result<Self, PersistError> {
        if capacity == 0 {
            return Err(PersistError::InvalidCapacity);
        }
        let root = root.into();
        let (commands, inbox) = bounded(capacity);
        let (outbox, events) = bounded(capacity);
        let (startup, startup_inbox) = bounded(1);
        let worker = thread::Builder::new()
            .name("arrow-persist".into())
            .spawn(move || run_worker(root, inbox, outbox, startup_inbox))
            .map_err(PersistError::ThreadStart)?;
        Ok(Self {
            commands: Some(commands),
            startup: Some(startup),
            events,
            worker: Some(worker),
            metrics: PersistMetrics::default(),
            drain_events: Vec::new(),
            failed_saves: BTreeMap::new(),
        })
    }

    /// Startup only: allocate the next durable world incarnation before
    /// admission. The persistence worker seals the on-disk counter first.
    pub fn load_and_bump_world_incarnation(&self) -> Result<NonZeroU64, PersistError> {
        self.startup_request(StartupRequest::AllocateIncarnation)
    }

    /// Startup only: restore all committed N2 primary-overworld chunk overlays
    /// in numeric (x,z) order. The persisted directory is the existing
    /// worlds/<hex world key>/chunks path; other dimensions are not flattened
    /// into a record type that carries no world identity.
    pub fn list_chunk_deltas(&self) -> Result<Vec<ChunkDeltaRecord>, PersistError> {
        self.startup_request(StartupRequest::ListChunkDeltas)
    }

    fn startup_request<T>(&self, request: impl FnOnce(Sender<Result<T, PersistError>>) -> StartupRequest) -> Result<T, PersistError> {
        if self.metrics.accepted != 0 || self.commands.is_none() {
            return Err(PersistError::InvalidRecord("persistence startup queries require an open handle before tick commands".into()));
        }
        let sender = self.startup.as_ref().ok_or(PersistError::WorkerDisconnected)?;
        let (reply, receiver) = bounded(1);
        // R2 boundary: only startup waits for a private owned reply, not the
        // tick-side completion queue. There can be no accepted tick commands.
        sender.send(request(reply)).map_err(|_| PersistError::WorkerDisconnected)?;
        receiver.recv().map_err(|_| PersistError::WorkerDisconnected)?
    }

    /// Never waits for the worker. No command is silently dropped on overflow.
    pub fn try_submit(&mut self, command: PersistCommand) -> Result<(), SubmitError> {
        let is_save = command.is_save();
        let Some(sender) = &self.commands else {
            self.metrics.queue_closed += 1;
            return Err(SubmitError::Closed(Box::new(command)));
        };
        match sender.try_send(command) {
            Ok(()) => {
                self.metrics.accepted += 1;
                self.metrics.pending_commands += 1;
                if is_save {
                    self.metrics.pending_saves += 1;
                }
                Ok(())
            }
            Err(TrySendError::Full(command)) => {
                self.metrics.queue_full += 1;
                Err(SubmitError::Full(Box::new(command)))
            }
            Err(TrySendError::Disconnected(command)) => {
                self.metrics.queue_closed += 1;
                Err(SubmitError::Closed(Box::new(command)))
            }
        }
    }

    /// Tick-side result drain: returns None only when no result is ready.
    pub fn poll_event(&mut self) -> Result<Option<PersistEvent>, PersistError> {
        match self.events.try_recv() {
            Ok(event) => {
                self.observe(&event);
                Ok(Some(event))
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(PersistError::WorkerDisconnected),
        }
    }

    pub fn metrics(&self) -> PersistMetrics {
        self.metrics
    }

    /// Only for shutdown. Closing the command sender is a lossless drain signal:
    /// the worker finishes every accepted FIFO command before exiting. Drain
    /// results concurrently so a full completion channel cannot deadlock shutdown.
    /// A timeout keeps the join handle and consumed events for another attempt.
    pub fn shutdown_and_drain(&mut self, timeout: Duration) -> Result<ShutdownReport, PersistError> {
        if self.worker.is_none() {
            return Err(PersistError::AlreadyShutdown);
        }
        let deadline = Instant::now().checked_add(timeout).ok_or(PersistError::DrainTimeout)?;
        drop(self.commands.take());
        drop(self.startup.take());
        loop {
            match self.events.recv_deadline(deadline) {
                Ok(event) => {
                    self.observe(&event);
                    self.drain_events.push(event);
                }
                Err(RecvTimeoutError::Timeout) => return Err(PersistError::DrainTimeout),
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        let worker = self.worker.take().ok_or(PersistError::AlreadyShutdown)?;
        worker.join().map_err(|_| PersistError::WorkerPanicked)?;
        if self.metrics.pending_commands != 0 {
            return Err(PersistError::WorkerDisconnected);
        }
        let report = ShutdownReport {
            metrics: self.metrics,
            events: std::mem::take(&mut self.drain_events),
        };
        if report.metrics.unresolved_failed_saves != 0
            || report.events.iter().any(|event| matches!(event, PersistEvent::Failed { .. }))
        {
            return Err(PersistError::ShutdownFailed(Box::new(report)));
        }
        Ok(report)
    }

    fn observe(&mut self, event: &PersistEvent) {
        self.metrics.completed += 1;
        self.metrics.pending_commands -= 1;
        match event {
            PersistEvent::Saved { key, generation } => {
                self.metrics.pending_saves -= 1;
                self.metrics.written += 1;
                if self.failed_saves.get(key).is_some_and(|failed| generation >= failed) {
                    self.failed_saves.remove(key);
                }
            }
            PersistEvent::Stale { .. } => {
                self.metrics.pending_saves -= 1;
                self.metrics.stale += 1;
            }
            PersistEvent::Loaded { .. } => self.metrics.loaded += 1,
            PersistEvent::Failed { command, .. } => {
                if let Some((key, generation)) = command.save_info() {
                    self.metrics.pending_saves -= 1;
                    self.failed_saves.entry(key).and_modify(|old| *old = (*old).max(generation)).or_insert(generation);
                }
                self.metrics.failed += 1;
            }
        }
        self.metrics.unresolved_failed_saves = self.failed_saves.len();
    }
}

#[derive(Default)]
struct GenerationState {
    // Only I/O ordering metadata. The authoritative snapshot stays in game state
    // until dispatched and thereafter in its on-disk record, not a shadow map.
    newest_seen: Option<SaveGen>,
    durable: Option<SaveGen>,
}

struct DiskWorker {
    root: PathBuf,
    generations: BTreeMap<PersistKey, GenerationState>,
}

fn run_worker(root: PathBuf, commands: Receiver<PersistCommand>, events: Sender<PersistEvent>, mut startup: Receiver<StartupRequest>) {
    let mut worker = DiskWorker { root, generations: BTreeMap::new() };
    loop {
        select! {
            recv(commands) -> command => {
                let Ok(command) = command else { break };
                let event = worker.execute(command);
                // R2 boundary: owned snapshot exchange with bounded completion backpressure.
                // Only this background thread can wait for a full completion queue.
                if events.send(event).is_err() {
                    // Abnormal owner drop: still process all accepted writes, but no
                    // acknowledged shutdown is possible.
                    tracing::error!("persistence completion recipient disconnected; outcome unacknowledged");
                }
            },
            recv(startup) -> request => match request {
                Ok(StartupRequest::AllocateIncarnation(reply)) => {
                    let _ = reply.send(allocate_world_incarnation(&worker.root));
                }
                Ok(StartupRequest::ListChunkDeltas(reply)) => {
                    let _ = reply.send(list_primary_chunk_deltas(&worker.root));
                }
                // Disable the closed private channel; the normal shutdown
                // path must still finish every accepted FIFO command.
                Err(_) => startup = never(),
            }
        }
    }
}

impl DiskWorker {
    fn execute(&mut self, command: PersistCommand) -> PersistEvent {
        let result = match &command {
            PersistCommand::Load(key) => read_record(&self.root, key)
                .map(|record| PersistEvent::Loaded { key: key.clone(), record }),
            PersistCommand::SavePlayer(_) | PersistCommand::SaveWorld { .. } => self.save(&command),
        };
        match result {
            Ok(event) => event,
            Err(error) => PersistEvent::Failed { command, error },
        }
    }

    fn save(&mut self, command: &PersistCommand) -> Result<PersistEvent, PersistError> {
        let (key, generation) = command.save_info().ok_or_else(|| {
            PersistError::InvalidRecord("load command is not a save".into())
        })?;
        let state = match self.generations.entry(key.clone()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                // First write for this key after every restart consults disk.
                // Corruption or an unsupported schema fails closed.
                let durable = read_record(&self.root, &key)?.map(|record| record.generation());
                entry.insert(GenerationState { newest_seen: durable, durable })
            }
        };
        if let Some(newest) = state.newest_seen.filter(|newest| {
            generation < *newest || state.durable.is_some_and(|durable| generation <= durable)
        }) {
            return Ok(PersistEvent::Stale { key, generation, newest_seen: newest });
        }
        // Mark the newest observed generation even on a failed write; an older
        // snapshot must not replace it. A failed generation may be retried.
        state.newest_seen = Some(generation);
        let path = key.path(&self.root);
        match command {
            PersistCommand::SavePlayer(record) => {
                record.validate()?;
                write_json(&path, record)?;
            }
            PersistCommand::SaveWorld { delta: WorldDeltaRecord::Chunk(record), .. } => {
                record.validate()?;
                write_json(&path, record)?;
            }
            PersistCommand::SaveWorld { delta: WorldDeltaRecord::Drops(record), .. } => {
                record.validate()?;
                write_json(&path, record)?;
            }
            PersistCommand::Load(_) => {
                return Err(PersistError::InvalidRecord("load command is not a save".into()));
            }
        }
        state.durable = Some(generation);
        Ok(PersistEvent::Saved { key, generation })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WorldIncarnationRecord {
    schema_version: u32,
    world_incarnation: NonZeroU64,
}

/// Reject nonregular committed/temp paths before following or overwriting
/// them. A regular leftover temporary file never represents an acknowledged
/// incarnation: it may be replaced by the next atomic write.
fn check_regular_or_absent(path: &Path) -> Result<(), PersistError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(()),
        Ok(_) => Err(PersistError::InvalidRecord(format!("nonregular persistence path {}", path.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(path, error)),
    }
}

fn allocate_world_incarnation(root: &Path) -> Result<NonZeroU64, PersistError> {
    ensure_directory(root)?;
    // A stable lock inode (not the renamed counter inode) fences simultaneous
    // allocations as well as the single-worker/exclusive-root contract.
    let lock_path = root.join("world_incarnation.lock");
    check_regular_or_absent(&lock_path)?;
    let lock = OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(&lock_path).map_err(|source| io_error(&lock_path, source))?;
    lock.lock().map_err(|source| io_error(&lock_path, source))?;
    let path = root.join("world_incarnation.json");
    check_regular_or_absent(&path)?;
    check_regular_or_absent(&path.with_extension("json.tmp"))?;
    let next = match read_json::<WorldIncarnationRecord>(&path)? {
        None => NonZeroU64::MIN,
        Some(previous) => {
            if previous.schema_version != PERSIST_SCHEMA_VERSION {
                return Err(PersistError::UnsupportedSchema(previous.schema_version));
            }
            previous.world_incarnation.checked_add(1).ok_or_else(|| {
                PersistError::InvalidRecord("world incarnation exhausted".into())
            })?
        }
    };
    // Existing atomic writer syncs temp file, renames, and syncs the parent
    // directory on Unix before returning. Hold the lock through that boundary.
    write_json(&path, &WorldIncarnationRecord {
        schema_version: PERSIST_SCHEMA_VERSION, world_incarnation: next,
    })?;
    Ok(next)
}

fn list_primary_chunk_deltas(root: &Path) -> Result<Vec<ChunkDeltaRecord>, PersistError> {
    let world = WorldStorageKey::new("minecraft:overworld")?;
    let directory = root.join("worlds").join(world.directory_name()).join("chunks");
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.is_dir() => {},
        Ok(_) => return Err(PersistError::InvalidRecord(format!("non-directory chunk storage {}", directory.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io_error(&directory, error)),
    }
    let entries = fs::read_dir(&directory).map_err(|source| io_error(&directory, source))?;
    let mut chunks = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|source| io_error(&directory, source))?;
        let path = entry.path();
        // Only committed .json files are records; .json.tmp is never a receipt.
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") { continue; }
        let file_type = entry.file_type().map_err(|source| io_error(&path, source))?;
        if !file_type.is_file() {
            return Err(PersistError::InvalidRecord(format!("nonregular chunk snapshot {}", path.display())));
        }
        let malformed = || PersistError::InvalidRecord(format!("invalid chunk snapshot filename {}", path.display()));
        let stem = path.file_stem().and_then(|stem| stem.to_str()).ok_or_else(malformed)?;
        let (x,z) = stem.split_once('_').ok_or_else(malformed)?;
        let chunk = ChunkPos {
            x: x.parse().map_err(|_| malformed())?,
            z: z.parse().map_err(|_| malformed())?,
        };
        let key = PersistKey::Chunk { world: world.clone(), chunk };
        if path != key.path(root) { return Err(malformed()); }
        let Some(PersistRecord::Chunk(record)) = read_record(root, &key)? else {
            return Err(PersistError::InvalidRecord(format!("chunk snapshot disappeared {}", path.display())));
        };
        if chunks.insert(chunk, record).is_some() {
            return Err(PersistError::InvalidRecord("duplicate chunk snapshot position".into()));
        }
    }
    Ok(chunks.into_values().collect())
}

fn read_record(root: &Path, key: &PersistKey) -> Result<Option<PersistRecord>, PersistError> {
    let path = key.path(root);
    match key {
        PersistKey::Player(uuid) => {
            let Some(record) = read_json::<PlayerSaveRecord>(&path)? else { return Ok(None) };
            record.validate()?;
            if record.uuid != *uuid {
                return Err(PersistError::InvalidRecord("player snapshot UUID mismatch".into()));
            }
            Ok(Some(PersistRecord::Player(record)))
        }
        PersistKey::Chunk { chunk, .. } => {
            let Some(record) = read_json::<ChunkDeltaRecord>(&path)? else { return Ok(None) };
            record.validate()?;
            if record.chunk != *chunk {
                return Err(PersistError::InvalidRecord("chunk snapshot position mismatch".into()));
            }
            Ok(Some(PersistRecord::Chunk(record)))
        }
        PersistKey::Drops { .. } => {
            let Some(record) = read_json::<DropSaveRecord>(&path)? else { return Ok(None) };
            record.validate()?;
            Ok(Some(PersistRecord::Drops(record)))
        }
    }
}

fn io_error(path: &Path, source: std::io::Error) -> PersistError {
    PersistError::Io { path: path.to_owned(), source }
}

fn json_error(path: &Path, source: serde_json::Error) -> PersistError {
    PersistError::Json { path: path.to_owned(), source }
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, PersistError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(path, error)),
    };
    serde_json::from_reader(std::io::BufReader::new(file))
        .map(Some)
        .map_err(|source| json_error(path, source))
}

fn write_json<T: Serialize>(path: &Path, record: &T) -> Result<(), PersistError> {
    let parent = path.parent().ok_or_else(|| {
        PersistError::InvalidRecord("save path has no parent directory".into())
    })?;
    ensure_directory(parent)?;
    let temp = path.with_extension("json.tmp");
    let file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temp)
        .map_err(|source| io_error(&temp, source))?;
    let mut writer = std::io::BufWriter::new(file);
    serde_json::to_writer(&mut writer, record).map_err(|source| json_error(&temp, source))?;
    std::io::Write::flush(&mut writer).map_err(|source| io_error(&temp, source))?;
    writer.get_ref().sync_all().map_err(|source| io_error(&temp, source))?;
    drop(writer);
    fs::rename(&temp, path).map_err(|source| io_error(path, source))?;
    // Linux directory fsync seals the rename. A failure is surfaced, never
    // acknowledged as durable (even if the new bytes happened to be installed).
    #[cfg(unix)]
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|source| io_error(parent, source))?;
    Ok(())
}

/// Newly created directory entries must also be durable, not just the file rename.
fn ensure_directory(path: &Path) -> Result<(), PersistError> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        ensure_directory(parent)?;
    }
    fs::create_dir(path).map_err(|source| io_error(path, source))?;
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|source| io_error(parent, source))?;
    }
    Ok(())
}
