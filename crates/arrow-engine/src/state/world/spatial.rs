use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use arrow_game::types::{ChunkPos, EntityKey, PlayerId, Vec3d};

const CELL_SIZE: f64 = 16.0;
type BucketKey = (i32, i32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SpatialId {
    Player(PlayerId),
    Entity(EntityKey),
}

/// An index entry, not the authoritative entity/player position.
#[derive(Clone, Copy, Debug)]
pub struct SpatialEntry {
    pub id: SpatialId,
    pub position: Vec3d,
}

impl PartialEq for SpatialEntry {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for SpatialEntry {}
impl PartialOrd for SpatialEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for SpatialEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        self.id.cmp(&other.id)
    }
}

/// Canonical spatial owner edit, shared by player/entity transaction stages.
#[derive(Clone, Copy, Debug)]
pub enum SpatialChange {
    Insert(SpatialEntry),
    Remove(SpatialEntry),
    Relocate { from: SpatialEntry, to: Vec3d },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpatialError {
    InvalidPosition,
    InvalidRadius,
    AlreadyIndexed,
    MissingOrStaleEntry,
}

#[derive(Debug, Default)]
pub struct SpatialQuery {
    pub entries: Vec<SpatialEntry>,
    pub visited_buckets: usize,
    pub examined_entries: usize,
}

/// Derived spatial index. The owning entity/player supplies its old position
/// on relocation/removal. The locator stores only bucket addresses, never
/// a second authoritative position; both derived index parts install together.
#[derive(Debug, Default)]
pub struct SpatialCellGrid {
    cells: BTreeMap<BucketKey, BTreeSet<SpatialEntry>>,
    locations: BTreeMap<SpatialId, BucketKey>,
}

impl SpatialCellGrid {
    pub fn new() -> Self {
        Self::default()
    }

    fn coordinate(value: f64) -> Result<i32, SpatialError> {
        let cell = (value / CELL_SIZE).floor();
        if !cell.is_finite() || cell < f64::from(i32::MIN) || cell > f64::from(i32::MAX) {
            return Err(SpatialError::InvalidPosition);
        }
        Ok(cell as i32)
    }

    fn cell(pos: Vec3d) -> Result<BucketKey, SpatialError> {
        if !pos.is_finite() {
            return Err(SpatialError::InvalidPosition);
        }
        Ok((Self::coordinate(pos.x)?, Self::coordinate(pos.z)?))
    }

    /// Called by the state owner when a previously unindexed entity joins.
    pub fn insert(&mut self, entry: SpatialEntry) -> Result<(), SpatialError> {
        let key = Self::cell(entry.position)?;
        if self.locations.contains_key(&entry.id) {
            return Err(SpatialError::AlreadyIndexed);
        }
        if !self.cells.entry(key).or_default().insert(entry) {
            return Err(SpatialError::AlreadyIndexed);
        }
        self.locations.insert(entry.id, key);
        Ok(())
    }

    pub fn remove(&mut self, entry: SpatialEntry) -> Result<(), SpatialError> {
        let key = Self::cell(entry.position)?;
        if self.locations.get(&entry.id) != Some(&key) {
            return Err(SpatialError::MissingOrStaleEntry);
        }
        let Some(bucket) = self.cells.get_mut(&key) else {
            return Err(SpatialError::MissingOrStaleEntry);
        };
        if !bucket
            .get(&entry)
            .is_some_and(|stored| stored.position == entry.position)
        {
            return Err(SpatialError::MissingOrStaleEntry);
        }
        bucket.remove(&entry);
        self.locations.remove(&entry.id);
        if bucket.is_empty() {
            self.cells.remove(&key);
        }
        Ok(())
    }

    /// Reindex an authoritative move. Stage only the affected entries so a
    /// destination rejection never consumes the original entry.
    pub fn relocate(&mut self, from: SpatialEntry, to: Vec3d) -> Result<(), SpatialError> {
        self.prepare_changes(&[SpatialChange::Relocate { from, to }])?
            .install(self);
        Ok(())
    }

    /// Preflight-verified single-entity relocation without temporary overlay
    /// maps on the hot movement commit path.
    pub(super) fn prepare_single_relocate(
        &self,
        from: SpatialEntry,
        to: Vec3d,
    ) -> Result<PreparedSingleRelocate, SpatialError> {
        let from_key = Self::cell(from.position)?;
        let to_key = Self::cell(to)?;
        if self.locations.get(&from.id) != Some(&from_key) {
            return Err(SpatialError::MissingOrStaleEntry);
        }
        if !self
            .cells
            .get(&from_key)
            .and_then(|bucket| bucket.get(&from))
            .is_some_and(|stored| stored.position == from.position)
        {
            return Err(SpatialError::MissingOrStaleEntry);
        }
        if from_key != to_key
            && self
                .cells
                .get(&to_key)
                .is_some_and(|bucket| bucket.contains(&from))
        {
            return Err(SpatialError::AlreadyIndexed);
        }
        Ok(PreparedSingleRelocate {
            from,
            to: SpatialEntry {
                id: from.id,
                position: to,
            },
            from_key,
            to_key,
        })
    }

    pub(super) fn commit_single_relocate(
        &mut self,
        prepared: PreparedSingleRelocate,
        _mint: &arrow_game::change::CommitMint,
    ) {
        if prepared.from_key == prepared.to_key {
            if let Some(bucket) = self.cells.get_mut(&prepared.to_key) {
                bucket.replace(prepared.to);
            } else {
                self.cells
                    .entry(prepared.to_key)
                    .or_default()
                    .replace(prepared.to);
            }
        } else {
            if let Some(bucket) = self.cells.get_mut(&prepared.from_key) {
                bucket.remove(&prepared.from);
                if bucket.is_empty() {
                    self.cells.remove(&prepared.from_key);
                }
            }
            self.cells
                .entry(prepared.to_key)
                .or_default()
                .replace(prepared.to);
            self.locations.insert(prepared.to.id, prepared.to_key);
        }
    }

    /// Preflight all edits in supplied order against the live index and the
    /// sparse entry/locator overlay. No bucket or untouched entry is copied.
    pub(super) fn prepare_changes(
        &self,
        changes: &[SpatialChange],
    ) -> Result<PreparedSpatial, SpatialError> {
        let mut staged = PreparedSpatial::default();
        for &change in changes {
            match change {
                SpatialChange::Insert(entry) => staged.insert(self, entry)?,
                SpatialChange::Remove(entry) => staged.remove(self, entry)?,
                SpatialChange::Relocate { from, to } => {
                    Self::cell(to)?;
                    staged.remove(self, from)?;
                    staged.insert(
                        self,
                        SpatialEntry {
                            id: from.id,
                            position: to,
                        },
                    )?;
                }
            }
        }
        Ok(staged)
    }

    /// Exact horizontal chunk-view membership, independent of player height.
    /// Grid cells are the same 16x16 chunks used by the wire view. Visit
    /// only populated columns/buckets in the closed Chebyshev square.
    pub fn query_chunk_square(&self, center: ChunkPos, distance: u8) -> SpatialQuery {
        let distance = i32::from(distance);
        let min_x = center.x.saturating_sub(distance);
        let max_x = center.x.saturating_add(distance);
        let min_z = center.z.saturating_sub(distance);
        let max_z = center.z.saturating_add(distance);
        let mut result = SpatialQuery::default();
        let mut next_x = min_x;
        while next_x <= max_x {
            let Some((&(x, _), _)) = self
                .cells
                .range((next_x, i32::MIN)..=(max_x, i32::MAX))
                .next()
            else {
                break;
            };
            for (_, bucket) in self.cells.range((x, min_z)..=(x, max_z)) {
                result.visited_buckets += 1;
                result.examined_entries += bucket.len();
                result.entries.extend(bucket.iter().copied());
            }
            let Some(after) = x.checked_add(1) else {
                break;
            };
            next_x = after;
        }
        if result.visited_buckets > 1 {
            result.entries.sort_unstable_by_key(|entry| entry.id);
        }
        result
    }

    /// Exact three-dimensional distance. Only relevant horizontal buckets are
    /// visited; ordering is by typed ID and generation, not insertion order.
    /// Cost: O(c log b + k), c=populated x columns in the radius bounds,
    /// b=populated buckets, k=local candidate entries; multiple visited
    /// buckets add O(m log m) for m matches. For fixed Minecraft
    /// visibility/pickup radii, c is bounded independently of global entities.
    pub fn query_radius(&self, center: Vec3d, radius: f64) -> Result<SpatialQuery, SpatialError> {
        if !radius.is_finite() || radius < 0.0 {
            return Err(SpatialError::InvalidRadius);
        }
        Self::cell(center)?;
        let min_x = Self::coordinate(center.x - radius)?;
        let max_x = Self::coordinate(center.x + radius)?;
        let min_z = Self::coordinate(center.z - radius)?;
        let max_z = Self::coordinate(center.z + radius)?;
        let mut result = SpatialQuery::default();
        let radius_sq = radius * radius;
        // Jump to the next populated x column so even a very large radius
        // never enumerates billions of empty columns.
        let mut next_x = min_x;
        while next_x <= max_x {
            let Some((&(x, _), _)) = self
                .cells
                .range((next_x, i32::MIN)..=(max_x, i32::MAX))
                .next()
            else {
                break;
            };
            for (_, bucket) in self.cells.range((x, min_z)..=(x, max_z)) {
                result.visited_buckets += 1;
                for entry in bucket {
                    result.examined_entries += 1;
                    if center.distance_sq(entry.position) <= radius_sq {
                        result.entries.push(*entry);
                    }
                }
            }
            let Some(after) = x.checked_add(1) else {
                break;
            };
            next_x = after;
        }
        if result.visited_buckets > 1 {
            result.entries.sort_unstable_by_key(|entry| entry.id);
        }
        Ok(result)
    }
}

/// Final sparse postimage for one ID in one touched bucket. A removed
/// entry retains the validated preimage as an ID-keyed removal probe.
enum EntryDelta {
    Present(SpatialEntry),
    Removed(SpatialEntry),
}

/// Move-only prepared index changes. It owns only touched (bucket, ID)
/// deltas and derived locator changes, never a copy of a populated tree.
#[derive(Default)]
pub(super) struct PreparedSpatial {
    entries: BTreeMap<(BucketKey, SpatialId), EntryDelta>,
    locations: BTreeMap<SpatialId, Option<BucketKey>>,
}

impl PreparedSpatial {
    fn location(&self, grid: &SpatialCellGrid, id: SpatialId) -> Option<BucketKey> {
        match self.locations.get(&id) {
            Some(value) => *value,
            None => grid.locations.get(&id).copied(),
        }
    }

    /// View the latest staged value first, including explicit staged absence.
    /// BTreeSet lookup uses exactly the original ID-only Ord/Eq semantics.
    fn entry(
        &self,
        grid: &SpatialCellGrid,
        key: BucketKey,
        entry: SpatialEntry,
    ) -> Option<SpatialEntry> {
        match self.entries.get(&(key, entry.id)) {
            Some(EntryDelta::Present(staged)) => Some(*staged),
            Some(EntryDelta::Removed(_)) => None,
            None => grid
                .cells
                .get(&key)
                .and_then(|bucket| bucket.get(&entry).copied()),
        }
    }

    fn insert(&mut self, grid: &SpatialCellGrid, entry: SpatialEntry) -> Result<(), SpatialError> {
        let key = SpatialCellGrid::cell(entry.position)?;
        if self.location(grid, entry.id).is_some() || self.entry(grid, key, entry).is_some() {
            return Err(SpatialError::AlreadyIndexed);
        }
        self.entries
            .insert((key, entry.id), EntryDelta::Present(entry));
        self.locations.insert(entry.id, Some(key));
        Ok(())
    }

    fn remove(&mut self, grid: &SpatialCellGrid, entry: SpatialEntry) -> Result<(), SpatialError> {
        let key = SpatialCellGrid::cell(entry.position)?;
        if self.location(grid, entry.id) != Some(key) {
            return Err(SpatialError::MissingOrStaleEntry);
        }
        if !self
            .entry(grid, key, entry)
            .is_some_and(|stored| stored.position == entry.position)
        {
            return Err(SpatialError::MissingOrStaleEntry);
        }
        self.entries
            .insert((key, entry.id), EntryDelta::Removed(entry));
        self.locations.insert(entry.id, None);
        Ok(())
    }

    /// The world owner holds its unique mutable borrow from preflight until
    /// installation. The already-validated final entry deltas are installed
    /// directly, without fallible checks or fresh game decisions.
    pub(super) fn install(self, grid: &mut SpatialCellGrid) {
        for ((key, _), delta) in self.entries {
            match delta {
                EntryDelta::Present(entry) => {
                    // Ord/Eq compare only ID. replace (not insert) installs
                    // the exact updated position even for a same-cell move.
                    grid.cells.entry(key).or_default().replace(entry);
                }
                EntryDelta::Removed(entry) => {
                    if let Some(bucket) = grid.cells.get_mut(&key) {
                        bucket.remove(&entry);
                        if bucket.is_empty() {
                            grid.cells.remove(&key);
                        }
                    }
                }
            }
        }
        for (id, location) in self.locations {
            match location {
                Some(key) => {
                    grid.locations.insert(id, key);
                }
                None => {
                    grid.locations.remove(&id);
                }
            }
        }
    }
}

/// Move-only preflight result for a single validated spatial relocation.
/// Cannot be cloned, mutated, or replayed across commits.
#[derive(Debug)]
pub(crate) struct PreparedSingleRelocate {
    from: SpatialEntry,
    to: SpatialEntry,
    from_key: BucketKey,
    to_key: BucketKey,
}
