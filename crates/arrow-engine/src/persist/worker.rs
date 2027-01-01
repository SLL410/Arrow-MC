//! Single background writer; tick-side handles only exchange owned snapshots.

use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    num::NonZeroU64,
    path::PathBuf,
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use arrow_game::types::{BlockStateId, ChunkPos, SaveGen};
use arrow_world::arw::{
    v2::ArwV2ArchiveInput,
    wal::{DirectorySync, RegionCoord, WalError, WalSchemaBinding, WalValidation},
};
use crossbeam_channel::{
    Receiver, RecvTimeoutError, Sender, TryRecvError, TrySendError, bounded, never, select,
};
use thiserror::Error;
use uuid::Uuid;

use super::arw_wal::{
    ArwV2Bootstrap, MAX_OPS, PersistWalConfig, RegionArchiveCodec, WalCodecConfig, WalJournal,
};
use super::format::{
    ChunkDeltaRecord, CoupledSaveOp, DropSaveRecord, PlayerSaveRecord, WorldDeltaRecord,
    WorldStorageKey, allocate_world_incarnation, check_regular_or_absent,
    list_primary_chunk_deltas, read_record, write_json,
};
use super::region_store::{ArwRestoredChunk, ArwV2RegionStore, RestoredRegionChunk};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PersistKey {
    Player(Uuid),
    Chunk {
        world: WorldStorageKey,
        chunk: ChunkPos,
    },
    Drops {
        world: WorldStorageKey,
    },
}

#[derive(Debug)]
pub enum PersistCommand {
    SavePlayer(PlayerSaveRecord),
    SaveWorld {
        world: WorldStorageKey,
        delta: WorldDeltaRecord,
    },
    Load(PersistKey),
    SaveCoupled {
        tx_id: u64,
        ops: Vec<CoupledSaveOp>,
    },
    CompactRegionWal {
        world: WorldStorageKey,
        region: RegionCoord,
    },
}

impl PersistCommand {
    fn is_save(&self) -> bool {
        !matches!(self, Self::Load(_) | Self::CompactRegionWal { .. })
    }

    fn save_info(&self) -> Option<(PersistKey, SaveGen)> {
        match self {
            Self::SavePlayer(player) => Some((PersistKey::Player(player.uuid), player.save_gen)),
            Self::SaveWorld {
                world,
                delta: WorldDeltaRecord::Chunk(record),
            } => Some((
                PersistKey::Chunk {
                    world: world.clone(),
                    chunk: record.chunk,
                },
                record.save_gen,
            )),
            Self::SaveWorld {
                world,
                delta: WorldDeltaRecord::Drops(record),
            } => Some((
                PersistKey::Drops {
                    world: world.clone(),
                },
                record.save_gen,
            )),
            Self::Load(_) | Self::SaveCoupled { .. } | Self::CompactRegionWal { .. } => None,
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
    pub(super) fn generation(&self) -> SaveGen {
        match self {
            Self::Player(r) => r.save_gen,
            Self::Chunk(r) => r.save_gen,
            Self::Drops(r) => r.save_gen,
        }
    }
}

#[derive(Debug)]
pub enum PersistEvent {
    Saved {
        key: PersistKey,
        generation: SaveGen,
    },
    Stale {
        key: PersistKey,
        generation: SaveGen,
        newest_seen: SaveGen,
    },
    Loaded {
        key: PersistKey,
        record: Option<PersistRecord>,
    },
    CoupledSaved {
        tx_id: u64,
        generations: Vec<(PersistKey, SaveGen)>,
    },
    RegionWalCompacted {
        world: WorldStorageKey,
        region: RegionCoord,
    },
    /// Failed commands retain their snapshot so the owner can explicitly retry.
    Failed {
        command: PersistCommand,
        error: PersistError,
    },
}

#[derive(Debug, Error)]
pub enum PersistError {
    #[error("persistence I/O at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("persistence JSON at {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("unsupported persistence schema {0}")]
    UnsupportedSchema(u32),
    #[error("invalid persistence record: {0}")]
    InvalidRecord(String),
    #[error("invalid or incompatible persistence format: {0}")]
    InvalidFormat(String),
    #[error(transparent)]
    Wal(#[from] WalError),
    #[error("region WAL requires compaction before save: {world:?} {region:?}")]
    RegionCompactionRequired {
        world: WorldStorageKey,
        region: RegionCoord,
    },
    #[error("coupled journal outcome uncertain; reopen before further operations")]
    JournalUncertain,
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
    ReadRegionSections(
        WorldStorageKey,
        RegionCoord,
        Sender<Result<Vec<RestoredRegionChunk>, PersistError>>,
    ),
    ReadArwRegion(
        WorldStorageKey,
        RegionCoord,
        Sender<Result<Vec<ArwRestoredChunk>, PersistError>>,
    ),
}

struct StartupMetadata {
    wal_enabled: bool,
    arw_only: bool,
    tracked_regions: Vec<(WorldStorageKey, RegionCoord)>,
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
    failed_compactions: BTreeSet<(WorldStorageKey, RegionCoord)>,
    metadata: StartupMetadata,
}

impl PersistHandle {
    /// Start at server startup. The caller supplies an exclusive save root.
    pub fn start(root: impl Into<PathBuf>, capacity: usize) -> Result<Self, PersistError> {
        Self::start_inner(root.into(), capacity, None)
    }
    pub fn open(root: impl Into<PathBuf>, capacity: usize) -> Result<Self, PersistError> {
        Self::start(root, capacity)
    }
    pub fn open_with_wal(
        root: impl Into<PathBuf>,
        capacity: usize,
        config: PersistWalConfig,
    ) -> Result<Self, PersistError> {
        Self::start_inner(root.into(), capacity, Some(config.into()))
    }

    /// Open with a real archive codec while retaining the existing V1
    /// struct-literal API. All recovery, saves and compaction use the same worker.
    pub fn open_with_wal_codec(
        root: impl Into<PathBuf>,
        capacity: usize,
        schema: WalSchemaBinding,
        codec: Arc<dyn RegionArchiveCodec>,
        durability: Arc<dyn DirectorySync>,
        initial_regions: BTreeMap<(WorldStorageKey, RegionCoord), PathBuf>,
    ) -> Result<Self, PersistError> {
        // The bound codec must validate schema even for an empty region WAL.
        // AIR is the actual registry identity, not a synthetic validation op.
        codec.validate_block_state_id(schema, BlockStateId::AIR.0)?;
        Self::start_inner(
            root.into(),
            capacity,
            Some(WalCodecConfig {
                schema,
                codec,
                durability,
                initial_regions,
                bootstrap: None,
            }),
        )
    }

    /// Explicit ARWWLD02 mode; all disk discovery, staged base creation,
    /// recovery and validation happen on the sole worker before this returns.
    pub fn open_or_bootstrap_arw_v2(
        root: impl Into<PathBuf>,
        capacity: usize,
        schema: WalSchemaBinding,
        store: Arc<ArwV2RegionStore>,
        durability: Arc<dyn DirectorySync>,
        baseline_regions: BTreeMap<(WorldStorageKey, RegionCoord), ArwV2ArchiveInput>,
    ) -> Result<Self, PersistError> {
        store.validate_block_state_id(schema, BlockStateId::AIR.0)?;
        let codec: Arc<dyn RegionArchiveCodec> = store.clone();
        Self::start_inner(
            root.into(),
            capacity,
            Some(WalCodecConfig {
                schema,
                codec,
                durability,
                initial_regions: BTreeMap::new(),
                bootstrap: Some(ArwV2Bootstrap {
                    store,
                    baseline_regions,
                }),
            }),
        )
    }

    fn start_inner(
        root: PathBuf,
        capacity: usize,
        config: Option<WalCodecConfig>,
    ) -> Result<Self, PersistError> {
        if capacity == 0 {
            return Err(PersistError::InvalidCapacity);
        }
        let (commands, inbox) = bounded(capacity);
        let (outbox, events) = bounded(capacity);
        let (startup, startup_inbox) = bounded(1);
        let (ready, recovery) = bounded(1);
        let worker = thread::Builder::new()
            .name("arrow-persist".into())
            .spawn(move || run_worker(root, config, inbox, outbox, startup_inbox, ready))
            .map_err(PersistError::ThreadStart)?;
        let metadata = match recovery.recv() {
            Ok(Ok(metadata)) => metadata,
            Ok(Err(error)) => {
                worker.join().map_err(|_| PersistError::WorkerPanicked)?;
                return Err(error);
            }
            Err(_) => {
                worker.join().map_err(|_| PersistError::WorkerPanicked)?;
                return Err(PersistError::WorkerDisconnected);
            }
        };
        Ok(Self {
            commands: Some(commands),
            startup: Some(startup),
            events,
            worker: Some(worker),
            metrics: PersistMetrics::default(),
            drain_events: Vec::new(),
            failed_saves: BTreeMap::new(),
            failed_compactions: BTreeSet::new(),
            metadata,
        })
    }

    /// Actual opened region ownership sealed by the startup worker.
    pub fn wal_enabled(&self) -> bool {
        self.metadata.wal_enabled
    }
    pub fn arw_only(&self) -> bool {
        self.metadata.arw_only
    }
    pub fn tracked_regions(&self) -> Vec<(WorldStorageKey, RegionCoord)> {
        self.metadata.tracked_regions.clone()
    }
    pub fn initial_region_coords(&self) -> Vec<RegionCoord> {
        self.metadata
            .tracked_regions
            .iter()
            .map(|(_, coord)| *coord)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Startup only: replay the actual already-open region writer, not a
    /// competing second lease, and return its complete supported block image.
    pub fn read_region_sections(
        &self,
        world: &WorldStorageKey,
        coord: RegionCoord,
    ) -> Result<Vec<RestoredRegionChunk>, PersistError> {
        self.startup_request(|reply| {
            StartupRequest::ReadRegionSections(world.clone(), coord, reply)
        })
    }

    /// Startup-only typed ARW image. The established worker owns the lease
    /// and recovery; never open a second writer or consult chunk JSON.
    pub fn read_arw_region(
        &self,
        world: WorldStorageKey,
        region: RegionCoord,
    ) -> Result<Vec<ArwRestoredChunk>, PersistError> {
        self.startup_request(|reply| StartupRequest::ReadArwRegion(world, region, reply))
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

    fn startup_request<T>(
        &self,
        request: impl FnOnce(Sender<Result<T, PersistError>>) -> StartupRequest,
    ) -> Result<T, PersistError> {
        if self.metrics.accepted != 0 || self.commands.is_none() {
            return Err(PersistError::InvalidRecord(
                "persistence startup queries require an open handle before tick commands".into(),
            ));
        }
        let sender = self
            .startup
            .as_ref()
            .ok_or(PersistError::WorkerDisconnected)?;
        let (reply, receiver) = bounded(1);
        // R2 boundary: only startup waits for a private owned reply, not the
        // tick-side completion queue. There can be no accepted tick commands.
        sender
            .send(request(reply))
            .map_err(|_| PersistError::WorkerDisconnected)?;
        receiver
            .recv()
            .map_err(|_| PersistError::WorkerDisconnected)?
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

    /// Actual owned OS worker handle; no blocking join on the tick thread.
    pub fn is_worker_alive(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
    }

    /// Only for shutdown. Closing the command sender is a lossless drain signal:
    /// the worker finishes every accepted FIFO command before exiting. Drain
    /// results concurrently so a full completion channel cannot deadlock shutdown.
    /// A timeout keeps the join handle and consumed events for another attempt.
    pub fn shutdown_and_drain(
        &mut self,
        timeout: Duration,
    ) -> Result<ShutdownReport, PersistError> {
        if self.worker.is_none() {
            return Err(PersistError::AlreadyShutdown);
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(PersistError::DrainTimeout)?;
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
            || !self.failed_compactions.is_empty()
            || report
                .events
                .iter()
                .any(|event| matches!(event, PersistEvent::Failed { .. }))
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
                if self
                    .failed_saves
                    .get(key)
                    .is_some_and(|failed| generation >= failed)
                {
                    self.failed_saves.remove(key);
                }
            }
            PersistEvent::Stale { .. } => {
                self.metrics.pending_saves -= 1;
                self.metrics.stale += 1;
            }
            PersistEvent::Loaded { .. } => self.metrics.loaded += 1,
            PersistEvent::CoupledSaved { generations, .. } => {
                self.metrics.pending_saves -= 1;
                self.metrics.written += 1;
                for (key, generation) in generations {
                    if self
                        .failed_saves
                        .get(key)
                        .is_some_and(|failed| generation >= failed)
                    {
                        self.failed_saves.remove(key);
                    }
                }
            }
            PersistEvent::RegionWalCompacted { world, region } => {
                self.failed_compactions.remove(&(world.clone(), *region));
            }
            PersistEvent::Failed { command, .. } => {
                if command.is_save() {
                    self.metrics.pending_saves -= 1;
                }
                if let PersistCommand::CompactRegionWal { world, region } = command {
                    self.failed_compactions.insert((world.clone(), *region));
                }
                let infos = match command {
                    PersistCommand::SaveCoupled { ops, .. } => {
                        ops.iter().map(CoupledSaveOp::info).collect()
                    }
                    _ => command.save_info().into_iter().collect::<Vec<_>>(),
                };
                for (key, generation) in infos {
                    self.failed_saves
                        .entry(key)
                        .and_modify(|old| *old = (*old).max(generation))
                        .or_insert(generation);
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
    // Known-safe write failures may precede generation-state discovery.
    // Track the whole failed key footprint until an actual durable save
    // covers its generation; an older record or Stale is not recovery.
    failed_writes: BTreeMap<PersistKey, SaveGen>,
    journal: WalJournal,
}

fn run_worker(
    root: PathBuf,
    config: Option<WalCodecConfig>,
    commands: Receiver<PersistCommand>,
    events: Sender<PersistEvent>,
    mut startup: Receiver<StartupRequest>,
    ready: Sender<Result<StartupMetadata, PersistError>>,
) {
    let journal = match WalJournal::open(root.clone(), config) {
        Ok(journal) => journal,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    if ready
        .send(Ok(StartupMetadata {
            wal_enabled: journal.wal_enabled(),
            arw_only: journal.arw_only(),
            tracked_regions: journal.tracked_regions(),
        }))
        .is_err()
    {
        return;
    }
    let mut worker = DiskWorker {
        root,
        generations: BTreeMap::new(),
        failed_writes: BTreeMap::new(),
        journal,
    };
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
                    let _ = reply.send(worker.journal.healthy().and_then(|()| allocate_world_incarnation(&worker.root)));
                }
                Ok(StartupRequest::ListChunkDeltas(reply)) => {
                    let result = worker.journal.healthy().and_then(|()| {
                        if worker.journal.arw_only() {
                            return Err(PersistError::InvalidFormat("ARW-only startup cannot list chunk JSON".into()));
                        }
                        list_primary_chunk_deltas(&worker.root)
                    });
                    let _ = reply.send(result);
                }
                Ok(StartupRequest::ReadArwRegion(world, region, reply)) => {
                    let _ = reply.send(worker.journal.read_arw_region(&world, region));
                }
                Ok(StartupRequest::ReadRegionSections(world,coord,reply)) => {
                    let _ = reply.send(worker.journal.read_region_sections(&world,coord));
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
        let result = self.journal.healthy().and_then(|()| match &command {
            PersistCommand::Load(PersistKey::Chunk { .. })
            | PersistCommand::SaveWorld {
                delta: WorldDeltaRecord::Chunk(_),
                ..
            } if self.journal.arw_only() => Err(PersistError::InvalidFormat(
                "ARW-only chunks require the typed coupled persistence path".into(),
            )),
            PersistCommand::Load(key) => {
                if self.failed_writes.contains_key(key) {
                    return Err(PersistError::InvalidRecord(
                        "load blocked by an unresolved failed write".into(),
                    ));
                }
                read_record(&self.root, key).map(|record| PersistEvent::Loaded {
                    key: key.clone(),
                    record,
                })
            }
            PersistCommand::SavePlayer(_) | PersistCommand::SaveWorld { .. } => self.save(&command),
            PersistCommand::SaveCoupled { tx_id, ops } => self.save_coupled(*tx_id, ops),
            PersistCommand::CompactRegionWal { world, region } => self
                .journal
                .compact(world, *region)
                .map(|()| PersistEvent::RegionWalCompacted {
                    world: world.clone(),
                    region: *region,
                }),
        });
        match result {
            Ok(event) => {
                match &event {
                    PersistEvent::Saved { key, generation } => {
                        self.clear_write_failure(key, *generation)
                    }
                    PersistEvent::CoupledSaved { generations, .. } => {
                        for (key, generation) in generations {
                            self.clear_write_failure(key, *generation);
                        }
                    }
                    _ => {}
                }
                event
            }
            Err(error) => {
                // An uncertain journal already refuses every operation.
                // A healthy journal can still have rejected writes before
                // sealing intent, including a group failing validation.
                if self.journal.healthy().is_ok() {
                    match &command {
                        PersistCommand::SaveCoupled { ops, .. } => {
                            for op in ops {
                                self.note_write_failure(op.info());
                            }
                        }
                        _ => {
                            if let Some(info) = command.save_info() {
                                self.note_write_failure(info);
                            }
                        }
                    }
                }
                PersistEvent::Failed { command, error }
            }
        }
    }

    fn note_write_failure(&mut self, (key, generation): (PersistKey, SaveGen)) {
        self.failed_writes
            .entry(key)
            .and_modify(|failed| *failed = (*failed).max(generation))
            .or_insert(generation);
    }

    fn clear_write_failure(&mut self, key: &PersistKey, generation: SaveGen) {
        if self
            .failed_writes
            .get(key)
            .is_some_and(|&failed| generation >= failed)
        {
            self.failed_writes.remove(key);
        }
    }

    fn save(&mut self, command: &PersistCommand) -> Result<PersistEvent, PersistError> {
        let (key, generation) = command
            .save_info()
            .ok_or_else(|| PersistError::InvalidRecord("load command is not a save".into()))?;
        if self
            .failed_writes
            .get(&key)
            .is_some_and(|&failed| generation < failed)
        {
            return Err(PersistError::InvalidRecord(
                "write generation precedes an unresolved failed write".into(),
            ));
        }
        let state = match self.generations.entry(key.clone()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                // First write for this key after every restart consults disk.
                // Corruption or an unsupported schema fails closed.
                let durable = read_record(&self.root, &key)?.map(|record| record.generation());
                entry.insert(GenerationState {
                    newest_seen: durable,
                    durable,
                })
            }
        };
        if let Some(newest) = state.newest_seen.filter(|newest| {
            generation < *newest || state.durable.is_some_and(|durable| generation <= durable)
        }) {
            if self.failed_writes.contains_key(&key) {
                // Do not lose the retained retry payload via a Stale event:
                // no durable write was performed to resolve the failure.
                return Err(PersistError::InvalidRecord(
                    "stale write cannot resolve an unresolved failed write".into(),
                ));
            }
            return Ok(PersistEvent::Stale {
                key,
                generation,
                newest_seen: newest,
            });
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
            PersistCommand::SaveWorld {
                world,
                delta: WorldDeltaRecord::Chunk(record),
            } => {
                record.validate()?;
                if self.journal.wal_enabled() {
                    self.journal.save(
                        0,
                        &[CoupledSaveOp::Chunk {
                            world: world.clone(),
                            record: record.clone(),
                        }],
                    )?;
                } else {
                    write_json(&path, record)?;
                }
            }
            PersistCommand::SaveWorld {
                delta: WorldDeltaRecord::Drops(record),
                ..
            } => {
                record.validate()?;
                write_json(&path, record)?;
            }
            PersistCommand::Load(_)
            | PersistCommand::SaveCoupled { .. }
            | PersistCommand::CompactRegionWal { .. } => {
                return Err(PersistError::InvalidRecord("not a single-key save".into()));
            }
        }
        state.durable = Some(generation);
        Ok(PersistEvent::Saved { key, generation })
    }

    fn save_coupled(
        &mut self,
        tx_id: u64,
        ops: &[CoupledSaveOp],
    ) -> Result<PersistEvent, PersistError> {
        if ops.is_empty() || ops.len() > MAX_OPS {
            return Err(PersistError::InvalidRecord("coupled save count".into()));
        }
        let arw_only = self.journal.arw_only();
        let mut keys = BTreeSet::new();
        let mut generations = Vec::with_capacity(ops.len());
        for op in ops {
            match op {
                CoupledSaveOp::Chunk { .. } if arw_only => {
                    return Err(PersistError::InvalidFormat(
                        "legacy chunk in ARW-only coupled save".into(),
                    ));
                }
                CoupledSaveOp::ArwChunk { .. } if !arw_only => {
                    return Err(PersistError::InvalidFormat(
                        "typed ARW chunk requires ARW-only storage".into(),
                    ));
                }
                _ => {}
            }
            op.validate()?;
            let (key, generation) = op.info();
            if !keys.insert(key.clone()) {
                return Err(PersistError::InvalidRecord(
                    "duplicate coupled save key".into(),
                ));
            }
            generations.push((key, generation));
        }

        // Discover the real durable fence for keys not yet seen this run.
        // ARW chunk generations are checked against the sole journal's
        // validated metadata in plan_arw; never look for chunk JSON here.
        // No generation is advanced until all members pass these checks.
        let mut initial = BTreeMap::new();
        for (key, generation) in &generations {
            let newest = match self.generations.get(key) {
                Some(state) => state.newest_seen,
                None => {
                    let durable = if arw_only && matches!(key, PersistKey::Chunk { .. }) {
                        None
                    } else {
                        // Preserve the journal's nonregular path rejection
                        // before reading the existing legacy/player/drop cut.
                        check_regular_or_absent(&key.path(&self.root))?;
                        read_record(&self.root, key)?.map(|record| record.generation())
                    };
                    initial.insert(key.clone(), durable);
                    durable
                }
            };
            if newest.is_some_and(|seen| *generation < seen)
                || self
                    .failed_writes
                    .get(key)
                    .is_some_and(|failed| generation < failed)
            {
                return Err(PersistError::InvalidRecord(
                    "stale coupled generation fence".into(),
                ));
            }
        }
        for (key, generation) in &generations {
            let state = self
                .generations
                .entry(key.clone())
                .or_insert_with(|| GenerationState {
                    newest_seen: None,
                    durable: initial.remove(key).flatten(),
                });
            state.newest_seen = Some(*generation);
        }

        // The whole accepted group retains its newest-seen fence on failure.
        // Only real durable success advances each durable generation. A
        // pre-intent pressure rejection is healthy and can be retried exactly.
        if let Err(error) = self.journal.save(tx_id, ops) {
            return Err(if self.journal.healthy().is_err() {
                PersistError::JournalUncertain
            } else {
                error
            });
        }
        for (key, generation) in &generations {
            self.generations.insert(
                key.clone(),
                GenerationState {
                    newest_seen: Some(*generation),
                    durable: Some(*generation),
                },
            );
        }
        Ok(PersistEvent::CoupledSaved { tx_id, generations })
    }
}
