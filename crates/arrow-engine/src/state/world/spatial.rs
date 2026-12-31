use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use arrow_game::types::{EntityKey, PlayerId, Vec3d};

const CELL_SIZE: f64 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SpatialId {
    Player(PlayerId),
    Entity(EntityKey),
}

impl SpatialId {
    // Numeric, fixed-length key: discriminant, id, generation, big endian.
    fn sort_key(self) -> [u8; 13] {
        let (kind, id, generation) = match self {
            Self::Player(id) => (0, id.0, 0),
            Self::Entity(key) => (1, key.id.0, key.r#gen.0),
        };
        let mut bytes = [0; 13];
        bytes[0] = kind;
        bytes[1..9].copy_from_slice(&id.to_be_bytes());
        bytes[9..].copy_from_slice(&generation.to_be_bytes());
        bytes
    }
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
/// on relocation/removal; no secondary authoritative id->position table.
#[derive(Debug, Default)]
pub struct SpatialCellGrid {
    cells: BTreeMap<(i32, i32), BTreeSet<SpatialEntry>>,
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

    fn cell(pos: Vec3d) -> Result<(i32, i32), SpatialError> {
        if !pos.is_finite() {
            return Err(SpatialError::InvalidPosition);
        }
        Ok((Self::coordinate(pos.x)?, Self::coordinate(pos.z)?))
    }

    /// Called by the state owner when a previously unindexed entity joins.
    pub fn insert(&mut self, entry: SpatialEntry) -> Result<(), SpatialError> {
        let key = Self::cell(entry.position)?;
        if self.cells.entry(key).or_default().insert(entry) {
            Ok(())
        } else {
            Err(SpatialError::AlreadyIndexed)
        }
    }

    pub fn remove(&mut self, entry: SpatialEntry) -> Result<(), SpatialError> {
        let key = Self::cell(entry.position)?;
        let Some(bucket) = self.cells.get_mut(&key) else {
            return Err(SpatialError::MissingOrStaleEntry);
        };
        if !bucket.get(&entry).is_some_and(|stored| stored.position == entry.position) {
            return Err(SpatialError::MissingOrStaleEntry);
        }
        bucket.remove(&entry);
        if bucket.is_empty() {
            self.cells.remove(&key);
        }
        Ok(())
    }

    /// Reindex an authoritative move. All fallible checks precede mutation.
    pub fn relocate(&mut self, from: SpatialEntry, to: Vec3d) -> Result<(), SpatialError> {
        let old_key = Self::cell(from.position)?;
        let new_key = Self::cell(to)?;
        if !self.cells.get(&old_key).and_then(|b| b.get(&from))
            .is_some_and(|stored| stored.position == from.position)
        {
            return Err(SpatialError::MissingOrStaleEntry);
        }
        if old_key != new_key && self.cells.get(&new_key).is_some_and(|b| b.contains(&from)) {
            return Err(SpatialError::AlreadyIndexed);
        }
        self.remove(from)?;
        self.insert(SpatialEntry { id: from.id, position: to })
    }

    /// Exact three-dimensional distance. Only relevant horizontal buckets are
    /// visited; ordering is by typed ID and generation, not insertion order.
    /// Cost: O(c log b + k), c=populated x columns in the radius bounds,
    /// b=populated buckets, k=local candidate entries. For fixed Minecraft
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
            let Some((&(x, _), _)) = self.cells.range((next_x, i32::MIN)..=(max_x, i32::MAX)).next() else {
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
            let Some(after) = x.checked_add(1) else { break; };
            next_x = after;
        }
        radix_order(&mut result.entries);
        Ok(result)
    }
}

/// Stable least-significant-byte radix sort. Fixed-width IDs avoid O(k log k)
/// comparison sorting after collecting the local candidates.
fn radix_order(entries: &mut [SpatialEntry]) {
    if entries.len() < 2 {
        return;
    }
    let mut scratch = entries.to_vec();
    for byte in (0..13).rev() {
        let mut offsets = [0usize; 256];
        for entry in entries.iter() {
            offsets[usize::from(entry.id.sort_key()[byte])] += 1;
        }
        let mut position = 0;
        for offset in &mut offsets {
            let count = *offset;
            *offset = position;
            position += count;
        }
        for entry in entries.iter() {
            let offset = &mut offsets[usize::from(entry.id.sort_key()[byte])];
            scratch[*offset] = *entry;
            *offset += 1;
        }
        entries.copy_from_slice(&scratch);
    }
}
