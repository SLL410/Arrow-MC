//! Versioned snapshots at the persistence boundary. No live game-state owner.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    num::NonZeroU64,
    path::{Path, PathBuf},
};

use arrow_game::{
    item::ItemStack,
    types::{
        BlockEntityGen, BlockStateId, ChunkPos, EntityKey, GameMode, LocalPos, MobEffectId,
        Rotation, SaveGen, Vec3d,
    },
};
use arrow_world::{arw::wal::DirectorySync, nbt::TypedNbtCompound};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::worker::{PersistError, PersistKey, PersistRecord};

/// Version of the storage schema, independent of the snapshot generation.
pub const PERSIST_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WorldStorageKey(String);

impl WorldStorageKey {
    /// Stable instance/dimension storage key, not a filesystem path.
    pub fn new(name: impl Into<String>) -> Result<Self, PersistError> {
        let name = name.into();
        if name.is_empty() || name.len() > 100 {
            return Err(PersistError::InvalidRecord(
                "world storage key must be 1..=100 UTF-8 bytes".into(),
            ));
        }
        Ok(Self(name))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(super) fn directory_name(&self) -> String {
        hex::encode(self.0.as_bytes())
    }
}

impl Serialize for WorldStorageKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}
impl<'de> Deserialize<'de> for WorldStorageKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedEffect {
    pub effect: MobEffectId,
    pub amplifier: u8,
    pub remaining_ticks: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlayerSaveRecord {
    pub schema_version: u32,
    pub uuid: Uuid,
    pub save_gen: SaveGen,
    pub pos: Vec3d,
    pub rot: Rotation,
    pub gamemode: GameMode,
    pub allow_flight: bool,
    pub flying: bool,
    pub held_slot: u8,
    pub slots: BTreeMap<u8, ItemStack>,
    pub effects: Vec<SavedEffect>,
    /// Version 2 only. Older readers must reject rather than lose a held stack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_item: Option<Box<ItemStack>>,
}

impl PlayerSaveRecord {
    pub(crate) const CURSOR_VERSION: u32 = 2;

    pub(crate) fn valid_cursor_schema(&self) -> bool {
        match &self.cursor_item {
            None => self.schema_version == PERSIST_SCHEMA_VERSION,
            Some(stack) => self.schema_version == Self::CURSOR_VERSION && stack.count != 0,
        }
    }

    pub(super) fn validate(&self) -> Result<(), PersistError> {
        if !self.valid_cursor_schema() {
            return Err(invalid("player version and cursor item disagree"));
        }
        if !self.pos.is_finite() || !self.rot.yaw.is_finite() || !self.rot.pitch.is_finite() {
            return Err(invalid("non-finite player position or rotation"));
        }
        if self.held_slot >= 9
            || self
                .slots
                .iter()
                .any(|(&slot, item)| slot >= 41 || item.count == 0)
        {
            return Err(invalid("invalid held slot or inventory snapshot"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChunkDeltaRecord {
    pub schema_version: u32,
    pub chunk: ChunkPos,
    pub save_gen: SaveGen,
    // JSON object keys cannot encode LocalPos structs. Ordered entry pairs are
    // lossless, and unlike a normal map deserializer reject duplicate positions.
    #[serde(with = "block_entries")]
    pub blocks: BTreeMap<LocalPos, BlockStateId>,
}

impl ChunkDeltaRecord {
    pub(super) fn validate(&self) -> Result<(), PersistError> {
        validate_version(self.schema_version)?;
        // Public LocalPos fields and serde can bypass its constructor; use the
        // same absolute-Y storage envelope as live chunk indexing. The world
        // storage key is an identity, not a dimension height profile.
        if self
            .blocks
            .keys()
            .any(|pos| LocalPos::new(pos.x, pos.y, pos.z).is_none())
        {
            return Err(invalid("out-of-chunk block position"));
        }
        Ok(())
    }
}

/// ARW-only explicit postimages. Omission means untouched, never air or
/// deletion. Reverts are explicit block values, BE removal explicit None.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArwChunkDeltaRecord {
    pub schema_version: u32,
    pub chunk: ChunkPos,
    pub save_gen: SaveGen,
    #[serde(with = "block_entries")]
    pub blocks: BTreeMap<LocalPos, BlockStateId>,
    #[serde(with = "be_entries")]
    pub block_entities: BTreeMap<LocalPos, Option<PersistedBlockEntity>>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersistedBlockEntity {
    pub kind: String,
    pub generation: BlockEntityGen,
    pub nbt: TypedNbtCompound,
    pub container: Option<PersistedContainer>,
    pub container_rev: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistedContainer {
    pub capacity: usize,
    pub revision: u64,
    pub slots: BTreeMap<usize, ItemStack>,
}
impl ArwChunkDeltaRecord {
    pub fn validate(&self) -> Result<(), PersistError> {
        self.content_hash().map(|_| ())
    }
    /// Exact original input identity, including no-op SaveGen, explicit
    /// revert and deletion. No dependence on current durable terrain.
    pub fn content_hash(&self) -> Result<[u8; 32], PersistError> {
        validate_version(self.schema_version)?;
        if self.save_gen.0 == 0 || self.blocks.len() > 98_304 || self.block_entities.len() > 98_304
        {
            return Err(invalid("invalid ARW chunk generation or count"));
        }
        let mut digest = Sha256::new();
        digest.update(b"ARW-CHUNK-INPUT-v1\0");
        digest.update(self.schema_version.to_le_bytes());
        digest.update(self.chunk.x.to_le_bytes());
        digest.update(self.chunk.z.to_le_bytes());
        digest.update(self.save_gen.0.to_le_bytes());
        digest.update((self.blocks.len() as u32).to_le_bytes());
        for (pos, state) in &self.blocks {
            check_arw_pos(*pos)?;
            digest.update([pos.x]);
            digest.update(pos.y.to_le_bytes());
            digest.update([pos.z]);
            digest.update(state.0.to_le_bytes());
        }
        digest.update((self.block_entities.len() as u32).to_le_bytes());
        let mut payload_bytes = 0usize;
        for (pos, be) in &self.block_entities {
            check_arw_pos(*pos)?;
            digest.update([pos.x]);
            digest.update(pos.y.to_le_bytes());
            digest.update([pos.z]);
            if let Some(be) = be {
                // R565: the durable SaveGen identity is the original v1
                // canonical input, independent of the current disk codec.
                let bounded_input_error = || {
                    invalid(&format!(
                        "ARW chunk ({},{}) input payload limit {} bytes; whole epoch retained",
                        self.chunk.x,
                        self.chunk.z,
                        arrow_world::arw::wal::MAX_PAYLOAD
                    ))
                };
                let bytes = be.encode_payload_version(super::arw_be_codec::LEGACY_PAYLOAD_VERSION)
                    .map_err(|error| invalid(&format!(
                        "ARW chunk ({},{}) BE ({},{},{}) input validation (max {} bytes): {error}",
                        self.chunk.x, self.chunk.z, pos.x, pos.y, pos.z,
                        arrow_world::arw::wal::MAX_PAYLOAD
                    )))?;
                payload_bytes = payload_bytes
                    .checked_add(bytes.len())
                    .filter(|&size| size <= arrow_world::arw::wal::MAX_PAYLOAD)
                    .ok_or_else(bounded_input_error)?;
                digest.update([1]);
                digest.update((bytes.len() as u32).to_le_bytes());
                digest.update(&bytes);
            } else {
                digest.update([0]);
            }
        }
        Ok(digest.finalize().into())
    }
}
fn check_arw_pos(pos: LocalPos) -> Result<(), PersistError> {
    LocalPos::new(pos.x, pos.y, pos.z)
        .map(|_| ())
        .ok_or(invalid("out-of-chunk ARW position"))
}
mod be_entries {
    use super::*;
    use serde::de;
    pub fn serialize<S: Serializer>(
        entries: &BTreeMap<LocalPos, Option<PersistedBlockEntity>>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.collect_seq(entries)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<BTreeMap<LocalPos, Option<PersistedBlockEntity>>, D::Error> {
        let mut out = BTreeMap::new();
        for (pos, be) in Vec::<(LocalPos, Option<PersistedBlockEntity>)>::deserialize(d)? {
            if out.insert(pos, be).is_some() {
                return Err(de::Error::custom("duplicate ARW BE position"));
            }
        }
        Ok(out)
    }
}

/// Physical state for restoring a ground-item entity, including its generation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PersistedDrop {
    pub entity: EntityKey,
    pub pos: Vec3d,
    pub velocity: Vec3d,
    pub item: ItemStack,
    // Finite age is 0..=6000; infinite age has exactly one persisted
    // representation (infinite_age=true, age_ticks=0).
    pub age_ticks: u32,
    pub pickup_delay_ticks: u32,
    #[serde(default)]
    pub pickup_owner: Option<Uuid>,
    #[serde(default)]
    pub infinite_age: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DropSaveRecord {
    pub schema_version: u32,
    pub save_gen: SaveGen,
    pub drops: Vec<PersistedDrop>,
}

impl DropSaveRecord {
    pub(super) fn validate(&self) -> Result<(), PersistError> {
        validate_version(self.schema_version)?;
        let mut ids = BTreeSet::new();
        for drop in &self.drops {
            if !drop.pos.is_finite()
                || !drop.velocity.is_finite()
                || drop.item.count == 0
                || drop.pickup_delay_ticks > 32767
            {
                return Err(invalid("invalid ground-item snapshot"));
            }
            if (drop.infinite_age && drop.age_ticks != 0)
                || (!drop.infinite_age && drop.age_ticks > 6000)
            {
                return Err(invalid("invalid ground-item age"));
            }
            // Two generations of the same live entity ID cannot coexist.
            if !ids.insert(drop.entity.id) {
                return Err(invalid("duplicate ground-item entity ID"));
            }
        }
        Ok(())
    }
}

/// A world save snapshot. Chunk and ground-item writes have separate keys and
/// generations; atomicity spanning them requires the explicit coupled journal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum WorldDeltaRecord {
    Chunk(ChunkDeltaRecord),
    Drops(DropSaveRecord),
}

/// One full generation-fenced target snapshot in an atomic coupled save.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum CoupledSaveOp {
    Player(PlayerSaveRecord),
    Chunk {
        world: WorldStorageKey,
        record: ChunkDeltaRecord,
    },
    Drops {
        world: WorldStorageKey,
        record: DropSaveRecord,
    },
    ArwChunk {
        world: WorldStorageKey,
        record: ArwChunkDeltaRecord,
    },
}

impl CoupledSaveOp {
    pub(super) fn info(&self) -> (PersistKey, SaveGen) {
        match self {
            Self::Player(r) => (PersistKey::Player(r.uuid), r.save_gen),
            Self::Chunk { world, record } => (
                PersistKey::Chunk {
                    world: world.clone(),
                    chunk: record.chunk,
                },
                record.save_gen,
            ),
            Self::ArwChunk { world, record } => (
                PersistKey::Chunk {
                    world: world.clone(),
                    chunk: record.chunk,
                },
                record.save_gen,
            ),
            Self::Drops { world, record } => (
                PersistKey::Drops {
                    world: world.clone(),
                },
                record.save_gen,
            ),
        }
    }
    pub(super) fn validate(&self) -> Result<(), PersistError> {
        match self {
            Self::Player(r) => r.validate(),
            Self::Chunk { record, .. } => record.validate(),
            Self::Drops { record, .. } => record.validate(),
            Self::ArwChunk { record, .. } => record.validate(),
        }
    }
    /// Canonical serialization, not floating point PartialEq (e.g. -0.0).
    pub(super) fn matches(&self, disk: &PersistRecord) -> Result<bool, PersistError> {
        let compare =
            |a: Result<Vec<u8>, serde_json::Error>, b: Result<Vec<u8>, serde_json::Error>| {
                Ok(a.map_err(|e| invalid(&e.to_string()))?
                    == b.map_err(|e| invalid(&e.to_string()))?)
            };
        match (self, disk) {
            (Self::Player(a), PersistRecord::Player(b)) => {
                compare(serde_json::to_vec(a), serde_json::to_vec(b))
            }
            (Self::Chunk { record: a, .. }, PersistRecord::Chunk(b)) => {
                compare(serde_json::to_vec(a), serde_json::to_vec(b))
            }
            (Self::Drops { record: a, .. }, PersistRecord::Drops(b)) => {
                compare(serde_json::to_vec(a), serde_json::to_vec(b))
            }
            _ => Ok(false),
        }
    }
    pub(super) fn write_durable(
        &self,
        root: &Path,
        sync: &dyn DirectorySync,
    ) -> Result<(), PersistError> {
        let path = self.info().0.path(root);
        match self {
            Self::Player(record) => write_json_with(&path, record, Some(sync)),
            Self::Chunk { record, .. } => {
                reject_arw_only_chunk_json(root)?;
                write_json_with(&path, record, Some(sync))
            }
            Self::ArwChunk { .. } => Err(invalid("ARW-only chunks have no JSON writer")),
            Self::Drops { record, .. } => write_json_with(&path, record, Some(sync)),
        }
    }
}

fn validate_version(version: u32) -> Result<(), PersistError> {
    if version != PERSIST_SCHEMA_VERSION {
        return Err(PersistError::UnsupportedSchema(version));
    }
    Ok(())
}

fn invalid(reason: &str) -> PersistError {
    PersistError::InvalidRecord(reason.to_owned())
}

mod block_entries {
    use super::*;
    use serde::{Deserializer, Serializer, de};

    pub fn serialize<S>(
        blocks: &BTreeMap<LocalPos, BlockStateId>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_seq(blocks)
    }

    pub fn deserialize<'de, D>(
        deserializer: D,
    ) -> Result<BTreeMap<LocalPos, BlockStateId>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let entries = Vec::<(LocalPos, BlockStateId)>::deserialize(deserializer)?;
        let mut blocks = BTreeMap::new();
        for (pos, state) in entries {
            if blocks.insert(pos, state).is_some() {
                return Err(de::Error::custom("duplicate block position in snapshot"));
            }
        }
        Ok(blocks)
    }
}

impl PersistKey {
    pub(super) fn path(&self, root: &Path) -> PathBuf {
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

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WorldIncarnationRecord {
    schema_version: u32,
    world_incarnation: NonZeroU64,
}

/// Reject nonregular committed/temp paths before following or overwriting
/// them. A regular leftover temporary file never represents an acknowledged
/// incarnation: it may be replaced by the next atomic write.
pub(super) fn check_regular_or_absent(path: &Path) -> Result<(), PersistError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(()),
        Ok(_) => Err(PersistError::InvalidRecord(format!(
            "nonregular persistence path {}",
            path.display()
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(path, error)),
    }
}

pub(super) fn allocate_world_incarnation(root: &Path) -> Result<NonZeroU64, PersistError> {
    ensure_directory(root)?;
    // A stable lock inode (not the renamed counter inode) fences simultaneous
    // allocations as well as the single-worker/exclusive-root contract.
    let lock_path = root.join("world_incarnation.lock");
    check_regular_or_absent(&lock_path)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|source| io_error(&lock_path, source))?;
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
            previous
                .world_incarnation
                .checked_add(1)
                .ok_or_else(|| PersistError::InvalidRecord("world incarnation exhausted".into()))?
        }
    };
    // Existing atomic writer syncs temp file, renames, and syncs the parent
    // directory on Unix before returning. Hold the lock through that boundary.
    write_json(
        &path,
        &WorldIncarnationRecord {
            schema_version: PERSIST_SCHEMA_VERSION,
            world_incarnation: next,
        },
    )?;
    Ok(next)
}

/// Marker existence is sufficient to reject chunk JSON access, even on a
/// partial or damaged bootstrap. Never consult legacy file content in ARW mode.
fn reject_arw_only_chunk_json(root: &Path) -> Result<(), PersistError> {
    for name in ["arw_v2.mode", "arw_v2.ready"] {
        let path = root.join(name);
        match fs::symlink_metadata(&path) {
            Ok(_) => {
                return Err(PersistError::InvalidFormat(
                    "ARW-only chunk reads require the typed region owner".into(),
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error(&path, error)),
        }
    }
    Ok(())
}

pub(super) fn list_primary_chunk_deltas(
    root: &Path,
) -> Result<Vec<ChunkDeltaRecord>, PersistError> {
    reject_arw_only_chunk_json(root)?;
    let world = WorldStorageKey::new("minecraft:overworld")?;
    let directory = root
        .join("worlds")
        .join(world.directory_name())
        .join("chunks");
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return Err(PersistError::InvalidRecord(format!(
                "non-directory chunk storage {}",
                directory.display()
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io_error(&directory, error)),
    }
    let entries = fs::read_dir(&directory).map_err(|source| io_error(&directory, source))?;
    let mut chunks = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|source| io_error(&directory, source))?;
        let path = entry.path();
        // Only committed .json files are records; .json.tmp is never a receipt.
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let file_type = entry
            .file_type()
            .map_err(|source| io_error(&path, source))?;
        if !file_type.is_file() {
            return Err(PersistError::InvalidRecord(format!(
                "nonregular chunk snapshot {}",
                path.display()
            )));
        }
        let malformed = || {
            PersistError::InvalidRecord(format!(
                "invalid chunk snapshot filename {}",
                path.display()
            ))
        };
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(malformed)?;
        let (x, z) = stem.split_once('_').ok_or_else(malformed)?;
        let chunk = ChunkPos {
            x: x.parse().map_err(|_| malformed())?,
            z: z.parse().map_err(|_| malformed())?,
        };
        let key = PersistKey::Chunk {
            world: world.clone(),
            chunk,
        };
        if path != key.path(root) {
            return Err(malformed());
        }
        let Some(PersistRecord::Chunk(record)) = read_record(root, &key)? else {
            return Err(PersistError::InvalidRecord(format!(
                "chunk snapshot disappeared {}",
                path.display()
            )));
        };
        if chunks.insert(chunk, record).is_some() {
            return Err(PersistError::InvalidRecord(
                "duplicate chunk snapshot position".into(),
            ));
        }
    }
    Ok(chunks.into_values().collect())
}

pub(super) fn read_record(
    root: &Path,
    key: &PersistKey,
) -> Result<Option<PersistRecord>, PersistError> {
    let path = key.path(root);
    match key {
        PersistKey::Player(uuid) => {
            let Some(record) = read_json::<PlayerSaveRecord>(&path)? else {
                return Ok(None);
            };
            record.validate()?;
            if record.uuid != *uuid {
                return Err(PersistError::InvalidRecord(
                    "player snapshot UUID mismatch".into(),
                ));
            }
            Ok(Some(PersistRecord::Player(record)))
        }
        PersistKey::Chunk { chunk, .. } => {
            reject_arw_only_chunk_json(root)?;
            let Some(record) = read_json::<ChunkDeltaRecord>(&path)? else {
                return Ok(None);
            };
            record.validate()?;
            if record.chunk != *chunk {
                return Err(PersistError::InvalidRecord(
                    "chunk snapshot position mismatch".into(),
                ));
            }
            Ok(Some(PersistRecord::Chunk(record)))
        }
        PersistKey::Drops { .. } => {
            let Some(record) = read_json::<DropSaveRecord>(&path)? else {
                return Ok(None);
            };
            record.validate()?;
            Ok(Some(PersistRecord::Drops(record)))
        }
    }
}

pub(super) fn io_error(path: &Path, source: std::io::Error) -> PersistError {
    PersistError::Io {
        path: path.to_owned(),
        source,
    }
}

fn json_error(path: &Path, source: serde_json::Error) -> PersistError {
    PersistError::Json {
        path: path.to_owned(),
        source,
    }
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

pub(super) fn write_json<T: Serialize>(path: &Path, record: &T) -> Result<(), PersistError> {
    write_json_with(path, record, None)
}
fn write_json_with<T: Serialize>(
    path: &Path,
    record: &T,
    strict: Option<&dyn DirectorySync>,
) -> Result<(), PersistError> {
    let parent = path
        .parent()
        .ok_or_else(|| PersistError::InvalidRecord("save path has no parent directory".into()))?;
    let temp = path.with_extension("json.tmp");
    if let Some(sync) = strict {
        ensure_durable_directory(parent, sync)?;
        check_regular_or_absent(path)?;
        check_regular_or_absent(&temp)?;
    } else {
        ensure_directory(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temp)
        .map_err(|source| io_error(&temp, source))?;
    let mut writer = std::io::BufWriter::new(file);
    serde_json::to_writer(&mut writer, record).map_err(|source| json_error(&temp, source))?;
    std::io::Write::flush(&mut writer).map_err(|source| io_error(&temp, source))?;
    writer
        .get_ref()
        .sync_all()
        .map_err(|source| io_error(&temp, source))?;
    drop(writer);
    fs::rename(&temp, path).map_err(|source| io_error(path, source))?;
    // Linux directory fsync seals the rename. A failure is surfaced, never
    // acknowledged as durable (even if the new bytes happened to be installed).
    if let Some(sync) = strict {
        sync.sync_dir(parent).map_err(PersistError::Wal)?;
    } else {
        #[cfg(unix)]
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|source| io_error(parent, source))?;
    }
    Ok(())
}

pub(super) fn ensure_durable_directory(
    path: &Path,
    sync: &dyn DirectorySync,
) -> Result<(), PersistError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {
            if let Some(parent) = path.parent() {
                sync.sync_dir(if parent.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    parent
                })?;
            }
            return sync.sync_dir(path).map_err(PersistError::Wal);
        }
        Ok(_) => return Err(invalid("non-directory durable persistence path")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error(path, error)),
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    ensure_durable_directory(parent, sync)?;
    fs::create_dir(path).map_err(|e| io_error(path, e))?;
    sync.sync_dir(parent).map_err(PersistError::Wal)?;
    sync.sync_dir(path).map_err(PersistError::Wal)
}

/// Newly created directory entries must also be durable, not just the file rename.
fn ensure_directory(path: &Path) -> Result<(), PersistError> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        ensure_directory(parent)?;
    }
    fs::create_dir(path).map_err(|source| io_error(path, source))?;
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|source| io_error(parent, source))?;
    }
    Ok(())
}
