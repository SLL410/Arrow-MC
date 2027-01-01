//! ARWWAL01/ARWWAL02. All integer fields LE. V1 header is 20 bytes; V2 binds schema in 56 bytes.
//! Single process-exclusive region lease (std File::try_lock, Rust >=1.89).
//! Directory must be private to cooperating owners; no hostile concurrent
//! filesystem mutation. Local storage must honor durable file+directory sync.
//! ACK sidecar records the durable committed prefix: WAL sync THEN receipt
//! sync THEN return Ok(seq). Uncertain IO poisons writer; reopen, reconcile.
//! Recovery never discards an acknowledged corrupt record. Complete CRC-bad
//! last record is truncatable only outside the proven ACK prefix and only
//! if framing proves a single trailing attempted record. No magic scanning.
//! Generation manifest is the commit point; never remove/overwrite old base
//! or WAL before publication. Legacy names are logical paths/gen0 only.
//! Old data generations retained until separately authorized verified GC.
//! Arbitrary post-sync disk loss/receipt truncation is not a power-loss
//! model; cannot prove durability if storage violates sync. Quarantine on
//! detected durable corruption. No implicit fallback to older generations.
//! Readers MUST resolve active generation, not open canonical stale gen0.

#![forbid(unsafe_code)]
use super::{crc::crc32, v2::ChunkDurabilityMeta};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use thiserror::Error;

mod codec;
mod ops;
mod overlay;
#[cfg(test)]
mod tests;
mod validator;
mod writer;

pub use codec::{WalRecord, decode_commit_chunk_delta_payload, encode_commit_chunk_delta_payload};
pub use ops::{WalBlockEdit, WalBlockEntityChange, WalBlockEntityRecord, WalOp};
pub use overlay::{
    BlockEntityEdit, CompactionPlan, CompactionResult, DurableBlockEntityEdits, LocalBlockEdits,
    LocalBlockIdEdits, RegionWalOverlay, WalReplayReport, WalValidation,
};
pub use validator::{ArchiveMutationProfile, ArchiveWalValidator, BlockEntityNbtEncoding};
pub use writer::{
    DirectorySync, FlushedRegionCut, RegionWalWriter, StdDirectorySync, open_region_v2,
};

use codec::*;
use ops::*;
use overlay::*;
use writer::*;

pub const WAL_HEADER_LEN: usize = 20;
pub(super) const WAL_HEADER_V2_LEN: usize = 56;
pub const MAX_PAYLOAD: usize = 16 * 1024 * 1024;
pub(super) const REC_HEAD: usize = 13;
pub(super) const REC_OVERHEAD: usize = 17;
pub(super) const ACK_HEADER: usize = 24;
pub(super) const ACK_LEN: usize = 52;
pub(super) const MAX_WAL_BYTES: u64 = 128 * 1024 * 1024;
pub(super) const MAX_RECORDS: usize = 262_144;
pub(super) const MAX_OVERLAY_EXPANDED: u64 = 256 * 1024 * 1024; // conservative owned-data/work budget, not measured RSS
pub(super) const MAX_DIRECTORY_ENTRIES: usize = 1_048_576;
pub(super) const MAX_BASE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub(super) const MAX_MANIFEST_BYTES: u64 = 8192;
pub(super) const MAX_GENERATIONS: u64 = 4096;
pub(super) const MAX_PALETTE: usize = 65_536;
pub(super) const MAX_BATCH: usize = 16 * 16 * 384;
pub(super) const MAX_STATE_BYTES: usize = 4096;
pub type Hash = [u8; 32];
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalSchemaBinding {
    pub data_version: u32,
    pub palette_hash: Hash,
}
#[derive(Debug, Error)]
pub enum WalError {
    #[error("IO: {0}")]
    Io(#[from] io::Error),
    #[error("invalid WAL operation: {0}")]
    Invalid(&'static str),
    #[error("corrupt region; quarantine, do not silently fall back: {0}")]
    Corrupt(&'static str),
    #[error("bounded WAL capacity; compact/backpressure: {0}")]
    Limit(&'static str),
    #[error("region lease unavailable: {0}")]
    Lease(String),
    #[error("missing or incompatible generation manifest")]
    MissingManifest,
    #[error("compaction conflict: {0}")]
    Conflict(&'static str),
    #[error("commit outcome uncertain; writer poisoned, reopen: {0}")]
    Uncertain(String),
    #[error("writer poisoned; reopen")]
    Poisoned,
    #[error("durable directory barrier unavailable: {0}")]
    DurabilityUnavailable(&'static str),
    #[error("WAL schema/palette upgrade requires replaying and compacting existing WAL first")]
    SchemaUpgradeRequiresCompaction,
}
pub type WalResult<T> = std::result::Result<T, WalError>;
pub(super) type Result<T> = WalResult<T>;
pub(super) fn sha(b: &[u8]) -> Hash {
    Sha256::digest(b).into()
}
pub(super) fn invalid<T>(s: &'static str) -> Result<T> {
    Err(WalError::Invalid(s))
}
pub(super) fn corrupt<T>(s: &'static str) -> Result<T> {
    Err(WalError::Corrupt(s))
}
pub(super) fn limit(n: usize, m: usize, s: &'static str) -> Result<()> {
    if n > m {
        Err(WalError::Limit(s))
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RegionCoord {
    pub rx: i32,
    pub rz: i32,
}
impl RegionCoord {
    pub fn from_chunk(cx: i32, cz: i32) -> Self {
        Self {
            rx: cx.div_euclid(32),
            rz: cz.div_euclid(32),
        }
    }
}
pub(super) fn stem(c: RegionCoord) -> String {
    format!("r.{}.{}", c.rx, c.rz)
}
pub fn region_arw_path(dir: &Path, c: RegionCoord) -> PathBuf {
    dir.join(format!("{}.arw", stem(c)))
}
pub fn region_wal_path(dir: &Path, c: RegionCoord) -> PathBuf {
    dir.join(format!("{}.arw.wal", stem(c)))
}
