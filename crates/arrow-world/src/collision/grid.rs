use super::*;

/// Memory-compact per-section block-state storage for collision queries.
///
/// All-air or uniform sections occupy only 8 bytes (`Uniform`), keeping RAM usage
/// minimal across 4,096-chunk dungeon maps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollisionSection {
    Uniform(u32),
    Dense16(Box<[u16; SECTION_VOLUME]>),
    Dense32(Box<[u32; SECTION_VOLUME]>),
}

impl Default for CollisionSection {
    fn default() -> Self {
        Self::Uniform(0)
    }
}

impl CollisionSection {
    /// Converts a decoded block section into compact collision storage.
    #[must_use]
    pub fn from_decoded(sec: &DecodedBlockSection) -> Self {
        match sec {
            DecodedBlockSection::Uniform(id) => Self::Uniform(*id),
            DecodedBlockSection::Dense(arr) => Self::from_dense_u32(arr),
        }
    }

    /// Packs a 4096-element block state array into `Uniform`, `Dense16`, or `Dense32`.
    #[must_use]
    pub fn from_dense_u32(arr: &[u32; SECTION_VOLUME]) -> Self {
        let first = arr[0];
        let mut all_same = true;
        let mut max_id = first;
        for &v in &arr[1..] {
            if v != first {
                all_same = false;
            }
            if v > max_id {
                max_id = v;
            }
        }
        if all_same {
            return Self::Uniform(first);
        }
        if max_id <= u32::from(u16::MAX) {
            let mut compact = Box::new([0u16; SECTION_VOLUME]);
            for (dst, &src) in compact.iter_mut().zip(arr.iter()) {
                *dst = src as u16;
            }
            Self::Dense16(compact)
        } else {
            Self::Dense32(Box::new(*arr))
        }
    }

    #[inline]
    #[must_use]
    pub fn get(&self, idx: usize) -> u32 {
        match self {
            Self::Uniform(id) => *id,
            Self::Dense16(arr) => u32::from(arr[idx]),
            Self::Dense32(arr) => arr[idx],
        }
    }

    #[inline]
    #[must_use]
    pub const fn is_all_air(&self) -> bool {
        matches!(self, Self::Uniform(0))
    }
}

/// 24 collision sections (`section_y = -4..=19`) for one chunk column.
#[derive(Debug, Clone)]
pub struct ChunkCollisionData {
    pub sections: [CollisionSection; SECTION_COUNT],
}

impl ChunkCollisionData {
    #[must_use]
    pub fn empty() -> Self {
        Self {
            sections: std::array::from_fn(|_| CollisionSection::Uniform(0)),
        }
    }

    #[must_use]
    pub fn from_decoded_chunk(chunk: &DecodedChunk) -> Self {
        Self {
            sections: std::array::from_fn(|idx| {
                CollisionSection::from_decoded(&chunk.sections[idx].blocks)
            }),
        }
    }

    #[inline]
    #[must_use]
    pub fn get_block(&self, lx: usize, world_y: i32, lz: usize) -> u32 {
        let sec_offset = (world_y >> 4) - MIN_SECTION_Y;
        if sec_offset < 0 || (sec_offset as usize) >= SECTION_COUNT {
            return 0;
        }
        let ly = (world_y & 0xF) as usize;
        self.sections[sec_offset as usize].get(section_block_index(lx & 0xF, ly, lz & 0xF))
    }
}

/// Immutable chunk-indexed collision world supporting swept AABB movement,
/// fluid contact detection, and 3D line-of-sight raycasts.
#[derive(Debug, Clone, Default)]
pub struct WorldCollisionGrid {
    chunks: HashMap<(i32, i32), ChunkCollisionData>,
}

impl WorldCollisionGrid {
    #[must_use]
    pub fn new() -> Self {
        Self {
            chunks: HashMap::new(),
        }
    }

    /// Builds a collision grid from a map of decoded chunks in parallel using Rayon.
    #[must_use]
    pub fn from_decoded_chunks(chunks: &HashMap<(i32, i32), DecodedChunk>) -> Self {
        let entries: Vec<(&(i32, i32), &DecodedChunk)> = chunks.iter().collect();
        let map: HashMap<(i32, i32), ChunkCollisionData> = entries
            .par_iter()
            .map(|&(&coord, chunk)| (coord, ChunkCollisionData::from_decoded_chunk(chunk)))
            .collect();
        Self { chunks: map }
    }

    /// Inserts a chunk's collision data directly (used by `.arrowmap` loader and builders).
    pub fn insert_chunk(&mut self, cx: i32, cz: i32, data: ChunkCollisionData) {
        self.chunks.insert((cx, cz), data);
    }

    /// Returns the number of loaded chunks in the collision grid.
    #[must_use]
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Exposes the underlying chunk map (e.g. for `.arrowmap` serialization).
    #[must_use]
    pub fn chunks(&self) -> &HashMap<(i32, i32), ChunkCollisionData> {
        &self.chunks
    }

    /// Returns the Minecraft 26.3 block state ID at world block `(x, y, z)`, or `0` (air) outside loaded chunks.
    #[inline]
    #[must_use]
    pub fn get_block_state(&self, x: i32, y: i32, z: i32) -> u32 {
        if !(MIN_Y..=MAX_Y).contains(&y) {
            return 0;
        }
        let cx = x >> 4;
        let cz = z >> 4;
        let Some(chunk) = self.chunks.get(&(cx, cz)) else {
            return 0;
        };
        chunk.get_block((x & 0xF) as usize, y, (z & 0xF) as usize)
    }

    /// Returns true if the block at `(x, y, z)` has non-empty solid collision geometry.
    #[inline]
    #[must_use]
    pub fn is_solid(&self, x: i32, y: i32, z: i32) -> bool {
        is_solid_in(self, x, y, z)
    }

    /// Appends all solid world-space collision AABBs for the block at `(x, y, z)`.
    #[inline]
    pub fn block_aabbs(&self, x: i32, y: i32, z: i32, out: &mut Vec<WorldAabb>) {
        block_aabbs_in(self, x, y, z, out);
    }

    /// Sweeps `aabb` by `delta` with optional automatic step-up up to `step_height` blocks.
    #[inline]
    #[must_use]
    pub fn move_aabb(&self, aabb: WorldAabb, delta: DVec3, step_height: f64) -> MoveOutcome {
        move_aabb_in(self, aabb, delta, step_height)
    }

    /// Checks whether `aabb` intersects water (including waterlogged blocks) or lava.
    #[inline]
    #[must_use]
    pub fn check_fluid_contacts(&self, aabb: WorldAabb) -> FluidContacts {
        check_fluid_contacts_in(self, aabb)
    }

    /// Casts a line-of-sight segment from `origin` to `target` using 3D voxel DDA and exact
    /// per-block AABB intersection, returning the nearest solid hit if occluded.
    #[inline]
    #[must_use]
    pub fn raycast_los(&self, origin: DVec3, target: DVec3) -> Option<RaycastHit> {
        raycast_los_in(self, origin, target)
    }
}

// ============================================================================
// Shared BlockStateRead Trait & Monomorphized Collision Kernels
// ============================================================================
