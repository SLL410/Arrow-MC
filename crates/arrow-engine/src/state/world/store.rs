//! Authoritative loaded chunks, startup restoration and world lifecycle.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::{mem::size_of, num::NonZeroU64};

use arrow_game::types::{
    BlockPos, BlockRead, BlockStateId, ChunkPos, ChunkRev, ItemRead, LocalPos, WorldRev,
};

use super::{
    BackgroundKind, BlockEntityData, Chunk, ChunkMetrics, ChunkSection, ChunkTickStager,
    SECTION_COUNT, SECTION_VOLUME, SpatialCellGrid, WorldError,
    background::InFlight,
    metrics::{SectionLedger, SectionUse, section_address, section_payload},
};

/// Single startup/lifecycle owner supplies a fresh nonzero starting
/// incarnation for its session. No process-global mutable state is used.
#[derive(Debug)]
pub struct WorldIncarnationAllocator {
    next: Option<NonZeroU64>,
}

impl WorldIncarnationAllocator {
    pub fn new(first: NonZeroU64) -> Self {
        Self { next: Some(first) }
    }

    pub fn create_world(&mut self, max_bg_jobs: usize) -> Result<WorldState, WorldError> {
        let incarnation = self.next.ok_or(WorldError::IncarnationExhausted)?;
        self.next = incarnation.get().checked_add(1).and_then(NonZeroU64::new);
        Ok(WorldState::new_with_incarnation(max_bg_jobs, incarnation))
    }
}

/// Owned read image for the wire encoder. Block states retain the
/// authoritative section/index order; no lighting or biome is synthesized.
#[derive(Debug)]
pub struct ChunkWireSnapshot {
    pub sections: Vec<[u32; SECTION_VOLUME]>,
    pub biome_registry_id: i32,
    pub has_unsupported_block_entities: bool,
}

#[derive(Debug, Default)]
struct ResidentChunkAccount {
    sections: BTreeSet<usize>,
    /// The per-chunk payload except deduplicated section allocations, plus
    /// this coordinate's retained overlay (including unloaded coordinates).
    local_bytes: usize,
}

/// Each world owns its chunks, spatial index and background budget.
/// Chunk revisions are allocated from the world revision so a reload never
/// reuses a revision from an earlier chunk at the same coordinates.
#[derive(Debug)]
pub struct WorldState {
    pub(super) chunks: BTreeMap<ChunkPos, Chunk>,
    // Latest committed values at changed positions, retained across saves.
    pub(super) dirty_overlay: BTreeMap<ChunkPos, BTreeMap<LocalPos, BlockStateId>>,
    /// Actual committed BE positions; a missing record in a loaded chunk is a tombstone.
    dirty_be_positions: BTreeMap<ChunkPos, BTreeSet<LocalPos>>,
    pub(super) spatial: SpatialCellGrid,
    pub(super) metrics: ChunkMetrics,
    pub(super) section_ledger: SectionLedger,
    resident_accounts: BTreeMap<ChunkPos, ResidentChunkAccount>,
    resident_local_bytes: usize,
    pub(super) revision: WorldRev,
    be_gen_high_water: u64,
    // Derived from committed loaded BE records; used without an idle scan.
    timed_block_entities: BTreeSet<BlockPos>,
    pub(super) jobs: BTreeMap<(ChunkPos, BackgroundKind), InFlight>,
    // Each dispatch watches only its actual loaded snapshot subset.
    pub(super) jobs_watching_chunk: BTreeMap<ChunkPos, BTreeSet<(ChunkPos, BackgroundKind)>>,
    pub(super) coalesced_refreshes: usize,
    // Each kind counts its registered active jobs plus coalesced refreshes.
    pub(super) pending_by_kind: [usize; 3],
    pub(super) max_bg_jobs: usize,
    pub(super) next_ticket: u64,
    world_incarnation: Option<NonZeroU64>,
    restore_open: bool,
    shared_air_section: Arc<ChunkSection>,
    pub(super) wire_dirty: BTreeSet<ChunkPos>,
}

impl WorldState {
    pub fn new(max_bg_jobs: usize) -> Self {
        Self {
            chunks: BTreeMap::new(),
            dirty_overlay: BTreeMap::new(),
            dirty_be_positions: BTreeMap::new(),
            spatial: SpatialCellGrid::new(),
            metrics: ChunkMetrics::default(),
            section_ledger: SectionLedger::default(),
            resident_accounts: BTreeMap::new(),
            resident_local_bytes: 0,
            revision: WorldRev(0),
            be_gen_high_water: 0,
            timed_block_entities: BTreeSet::new(),
            jobs: BTreeMap::new(),
            jobs_watching_chunk: BTreeMap::new(),
            coalesced_refreshes: 0,
            pending_by_kind: [0; 3],
            max_bg_jobs,
            next_ticket: 0,
            world_incarnation: None,
            restore_open: true,
            shared_air_section: Arc::new(ChunkSection::filled(BlockStateId::AIR)),
            wire_dirty: BTreeSet::new(),
        }
    }

    /// Registered live world. The startup allocator, not a fixture/default
    /// constant, supplies the unique incarnation for SDK handles.
    pub fn new_with_incarnation(max_bg_jobs: usize, incarnation: NonZeroU64) -> Self {
        let mut world = Self::new(max_bg_jobs);
        world.world_incarnation = Some(incarnation);
        world
    }

    pub fn world_incarnation(&self) -> Option<NonZeroU64> {
        self.world_incarnation
    }

    /// Close the startup restore gate permanently before live processing.
    pub fn finish_startup_restore(&mut self) {
        self.restore_open = false;
    }

    /// Preflight-verified single-entity relocation on the hot movement path.
    pub(crate) fn prepare_single_spatial_relocate(
        &self,
        from: super::SpatialEntry,
        to: arrow_game::types::Vec3d,
    ) -> Result<super::spatial::PreparedSingleRelocate, super::SpatialError> {
        self.spatial.prepare_single_relocate(from, to)
    }

    /// Commit a single preflight-verified spatial relocation while preserving
    /// the general transaction commit contract (restore gate + pending gauges).
    pub(crate) fn commit_single_spatial_relocate(
        &mut self,
        relocate: Option<super::spatial::PreparedSingleRelocate>,
        mint: &arrow_game::change::CommitMint,
    ) {
        if let Some(relocate) = relocate {
            self.spatial.commit_single_relocate(relocate, mint);
        }
        self.finish_startup_restore();
        self.refresh_pending();
    }

    pub fn revision(&self) -> WorldRev {
        self.revision
    }

    /// The durable restore owner supplies the historical floor, including
    /// removed entities. The world revision also fences current generation
    /// allocation, which uses the actual next world revision.
    pub fn seed_be_gen_high_water(&mut self, floor: u64) {
        self.be_gen_high_water = self.be_gen_high_water.max(floor);
        self.revision = WorldRev(self.revision.0.max(self.be_gen_high_water));
    }

    pub fn be_gen_high_water(&self) -> u64 {
        self.be_gen_high_water
    }

    /// Deterministic loaded furnace/hopper positions, derived only at owner
    /// mutation boundaries. Callers must recheck the actual BE before use.
    pub fn timed_block_entities(&self) -> &BTreeSet<BlockPos> {
        &self.timed_block_entities
    }
    pub fn has_timed_block_entities(&self) -> bool {
        !self.timed_block_entities.is_empty()
    }

    /// The chunk and local coordinates have already passed owner validation.
    /// A representable chunk origin is a multiple of 16, so adding 0..=15
    /// cannot overflow even at the positive i32 boundary.
    pub(super) fn block_entity_position(chunk: ChunkPos, local: LocalPos) -> BlockPos {
        BlockPos::new(
            chunk.x * 16 + i32::from(local.x),
            i32::from(local.y),
            chunk.z * 16 + i32::from(local.z),
        )
    }

    pub(super) fn is_timed_block_entity(data: &BlockEntityData) -> bool {
        matches!(
            data.kind.as_str(),
            "minecraft:furnace"
                | "minecraft:blast_furnace"
                | "minecraft:smoker"
                | "minecraft:hopper"
        )
    }

    pub(super) fn update_timed_block_entity(&mut self, pos: BlockPos, timed: bool) {
        if timed {
            self.timed_block_entities.insert(pos);
        } else {
            self.timed_block_entities.remove(&pos);
        }
    }

    fn index_timed_chunk(&mut self, pos: ChunkPos, chunk: &Chunk) {
        for (&local, data) in chunk.block_entities() {
            if Self::is_timed_block_entity(data) {
                self.timed_block_entities
                    .insert(Self::block_entity_position(pos, local));
            }
        }
    }
    pub fn metrics(&self) -> &ChunkMetrics {
        &self.metrics
    }
    pub fn spatial(&self) -> &SpatialCellGrid {
        &self.spatial
    }

    /// Account the actual post-install image of one touched coordinate.
    /// Chunk::heap_bytes already measures owned BE/light payload and section
    /// allocation bytes deduplicated within a chunk. Separate those shared
    /// sections, and update only changed allocation memberships across chunks.
    /// No chunk/overlay/world traversal occurs in begin_tick or metrics().
    pub(super) fn refresh_resident_chunk(&mut self, pos: ChunkPos) {
        let mut sections = BTreeMap::new();
        let mut local_bytes = 0;
        if let Some(chunk) = self.chunks.get(&pos) {
            for section in chunk.sections.iter() {
                sections.entry(section_address(section)).or_insert(section);
            }
            let shared: usize = sections
                .values()
                .map(|section| section_payload(section))
                .sum();
            local_bytes = chunk.heap_bytes() - shared;
        }
        // This cumulative overlay survives unload and is not an unsaved-byte
        // gauge. Match the existing logical map entry convention, not private
        // BTreeMap nodes or allocator capacity.
        if let Some(overlay) = self.dirty_overlay.get(&pos) {
            local_bytes += size_of::<ChunkPos>()
                + size_of::<BTreeMap<LocalPos, BlockStateId>>()
                + overlay.len() * (size_of::<LocalPos>() + size_of::<BlockStateId>());
        }

        if let Some(positions) = self.dirty_be_positions.get(&pos) {
            local_bytes += size_of::<ChunkPos>()
                + size_of::<BTreeSet<LocalPos>>()
                + positions.len() * size_of::<LocalPos>();
        }

        let previous = self.resident_accounts.remove(&pos).unwrap_or_default();
        for &id in &previous.sections {
            if !sections.contains_key(&id) {
                self.section_ledger.release(SectionUse::Resident, id);
            }
        }
        for (&id, section) in &sections {
            if !previous.sections.contains(&id) {
                self.section_ledger.retain(SectionUse::Resident, section);
            }
        }
        let accounted = self
            .resident_local_bytes
            .checked_sub(previous.local_bytes)
            .and_then(|bytes| bytes.checked_add(local_bytes))
            .is_some();
        debug_assert!(accounted, "resident local byte accounting");
        if !accounted {
            tracing::error!(?pos, "resident local byte accounting invariant failed");
        }
        self.resident_local_bytes = self
            .resident_local_bytes
            .saturating_sub(previous.local_bytes)
            .saturating_add(local_bytes);
        let sections = sections.into_keys().collect();
        if self.chunks.contains_key(&pos) || self.dirty_overlay.contains_key(&pos) {
            self.resident_accounts.insert(
                pos,
                ResidentChunkAccount {
                    sections,
                    local_bytes,
                },
            );
        }
        self.refresh_byte_gauges();
    }

    pub(super) fn refresh_byte_gauges(&mut self) {
        self.metrics.resident_chunk_bytes =
            self.resident_local_bytes + self.section_ledger.bytes(SectionUse::Resident);
        self.metrics.snapshot_retained_bytes = self.section_ledger.bytes(SectionUse::Snapshot);
        self.metrics.stale_arc_bytes = self.section_ledger.bytes(SectionUse::Stale);
    }

    pub fn shared_air_section(&self) -> &Arc<ChunkSection> {
        &self.shared_air_section
    }

    fn compact_section(&self, blocks: Box<[BlockStateId; SECTION_VOLUME]>) -> Arc<ChunkSection> {
        let section = ChunkSection::from_blocks(blocks);
        if section.is_uniform() == Some(BlockStateId::AIR) {
            Arc::clone(&self.shared_air_section)
        } else {
            Arc::new(section)
        }
    }

    /// Cumulative committed overlay for the persistence owner. Repeated
    /// saves must retain earlier edits as well as the latest edits, including
    /// a later change back to a base value. No full-chunk scan is performed.
    /// The persistence scheduler owns save generations and acknowledgement.
    pub fn dirty_chunk_deltas(&self) -> Vec<(ChunkPos, BTreeMap<LocalPos, BlockStateId>)> {
        self.dirty_overlay
            .iter()
            .filter(|(_, blocks)| !blocks.is_empty())
            .map(|(&pos, blocks)| (pos, blocks.clone()))
            .collect()
    }

    /// Only the actual touched chunk's cumulative values, including explicit reverts.
    pub fn dirty_chunk_delta(&self, pos: ChunkPos) -> Option<&BTreeMap<LocalPos, BlockStateId>> {
        self.dirty_overlay.get(&pos)
    }

    pub fn dirty_be_positions(&self, pos: ChunkPos) -> Option<&BTreeSet<LocalPos>> {
        self.dirty_be_positions.get(&pos)
    }

    pub(super) fn mark_committed_be_position(&mut self, chunk: ChunkPos, local: LocalPos) {
        self.dirty_be_positions
            .entry(chunk)
            .or_default()
            .insert(local);
    }

    /// Derived-index write access for the state owner after a committed
    /// entity/player lifecycle transition, not an authoritative state map.
    pub fn spatial_mut(&mut self) -> &mut SpatialCellGrid {
        &mut self.spatial
    }

    pub fn begin_tick(&mut self) {
        self.finish_startup_restore();
        self.metrics.begin_tick();
        self.refresh_pending();
    }

    fn advance_revision(&mut self) -> ChunkRev {
        self.revision = self.revision.next();
        ChunkRev(self.revision.0)
    }

    pub fn insert_chunk(&mut self, pos: ChunkPos, mut chunk: Chunk) -> Result<(), WorldError> {
        if self.chunks.contains_key(&pos) {
            return Err(WorldError::AlreadyLoaded);
        }
        let generation_floor = chunk
            .block_entities()
            .values()
            .map(|data| data.r#gen.0)
            .max()
            .unwrap_or(0);
        if self
            .revision
            .0
            .max(self.be_gen_high_water)
            .max(generation_floor)
            == u64::MAX
        {
            return Err(WorldError::RevisionExhausted);
        }
        Self::validate_chunk_position(pos)?;
        self.seed_be_gen_high_water(generation_floor);
        chunk.revision = self.advance_revision();
        chunk.light_wire_revision = chunk.revision;
        chunk.light_stamp = None;
        self.index_timed_chunk(pos, &chunk);
        self.chunks.insert(pos, chunk);
        self.refresh_chunk_watchers(pos);
        self.refresh_pending();
        Ok(())
    }

    /// Install a complete validated ARW image during startup. The caller
    /// supplies the actual historical BE generation floor and a nonzero
    /// chunk revision; no legacy overlay is synthesized or applied here.
    pub fn restore_arw_chunk(
        &mut self,
        pos: ChunkPos,
        mut chunk: Chunk,
        be_gen_high_water: u64,
    ) -> Result<(), WorldError> {
        if !self.restore_open {
            return Err(WorldError::StartupRestoreClosed);
        }
        if self.chunks.contains_key(&pos) {
            return Err(WorldError::AlreadyLoaded);
        }
        if self.dirty_overlay.contains_key(&pos) {
            return Err(WorldError::DuplicateChunkRestore);
        }
        Self::validate_chunk_position(pos)?;
        chunk.validate_restored()?;
        let generation_floor = chunk
            .block_entities()
            .values()
            .map(|data| data.r#gen.0)
            .max()
            .unwrap_or(0);
        // Keep the durable restored revision intact, but allocate a fresh
        // runtime stamp above every historical/live floor. A remove/restore
        // during the startup gate must not resurrect an old lighting ticket.
        let wire_floor = self
            .revision
            .0
            .max(self.be_gen_high_water)
            .max(be_gen_high_water)
            .max(generation_floor)
            .max(chunk.revision().0);
        let wire_revision = wire_floor
            .checked_add(1)
            .ok_or(WorldError::RevisionExhausted)?;
        self.seed_be_gen_high_water(be_gen_high_water.max(generation_floor));
        self.revision = WorldRev(wire_revision);
        chunk.light_wire_revision = ChunkRev(wire_revision);
        chunk.light_stamp = None;
        self.index_timed_chunk(pos, &chunk);
        self.chunks.insert(pos, chunk);
        self.refresh_chunk_watchers(pos);
        self.refresh_pending();
        Ok(())
    }

    /// Deterministic flat block column from an explicit caller-resolved
    /// official recipe. Each (positive thickness, state) begins at MIN_Y;
    /// remaining height is decoded air. No biome ID is invented.
    pub fn seed_flat_chunk(
        &mut self,
        pos: ChunkPos,
        layers: &[(i32, BlockStateId)],
    ) -> Result<(), WorldError> {
        if !self.restore_open {
            return Err(WorldError::StartupRestoreClosed);
        }
        if self.chunks.contains_key(&pos) {
            return Err(WorldError::AlreadyLoaded);
        }
        Self::validate_chunk_position(pos)?;
        use arrow_world::types::{CHUNK_WIDTH, MAX_Y_EXCLUSIVE, MIN_Y};
        if layers.is_empty() {
            return Err(WorldError::InvalidFlatLayers);
        }
        let mut upper = MIN_Y;
        for &(height, _) in layers {
            if height <= 0 {
                return Err(WorldError::InvalidFlatLayers);
            }
            upper = upper
                .checked_add(height)
                .ok_or(WorldError::InvalidFlatLayers)?;
            if upper > MAX_Y_EXCLUSIVE {
                return Err(WorldError::InvalidFlatLayers);
            }
        }
        let mut decoded = arrow_world::anvil::DecodedChunk::empty(pos.x, pos.z);
        let mut bottom = MIN_Y;
        for &(height, state) in layers {
            let top = bottom + height;
            for y in bottom..top {
                for z in 0..CHUNK_WIDTH {
                    for x in 0..CHUNK_WIDTH {
                        decoded.set_block(x, y, z, state.0);
                    }
                }
            }
            bottom = top;
        }
        let sections = decoded
            .sections
            .iter()
            .map(|section| {
                let mut blocks = Box::new([BlockStateId::AIR; SECTION_VOLUME]);
                for (index, block) in blocks.iter_mut().enumerate() {
                    *block = BlockStateId(section.get_block_by_index(index));
                }
                self.compact_section(blocks)
            })
            .collect();
        self.insert_chunk(pos, Chunk::new(sections, BTreeMap::new())?)
    }

    /// Import the real reusable courtyard block grid at startup. The caller
    /// supplies the validated official plains protocol registry ID. Generated
    /// frames/collision copies are not retained as competing state owners.
    pub fn ensure_courtyard_chunks(
        &mut self,
        official: &crate::official::OfficialData,
        biome_registry_id: u32,
    ) -> Result<usize, WorldError> {
        self.ensure_courtyard_chunks_with_radius(official, biome_registry_id, 1)
    }

    /// Startup-only fixed catalog. The original three-by-three demo is
    /// unchanged. Additional chunks reuse immutable compact sections with
    /// the same official foundation and checkerboard floor at y=64.
    pub fn ensure_courtyard_chunks_with_radius(
        &mut self,
        official: &crate::official::OfficialData,
        biome_registry_id: u32,
        radius: u8,
    ) -> Result<usize, WorldError> {
        if !self.restore_open {
            return Err(WorldError::StartupRestoreClosed);
        }
        if !(1..=16).contains(&radius) {
            return Err(WorldError::InvalidChunkPosition);
        }
        let wire_biome =
            i32::try_from(biome_registry_id).map_err(|_| WorldError::InvalidBiomeRegistryId)?;
        let loaded =
            arrow_world::map::build_demo_courtyard_with_biome("minecraft:plains", wire_biome, None);
        let base = loaded.collision.chunks();
        let mut positions: Vec<_> = base.keys().copied().collect();
        positions.sort_unstable();
        let mut pending = Vec::new();
        let mut validated = BTreeSet::new();
        // Validate and allocate every needed chunk before installing any.
        for (x, z) in positions {
            let pos = ChunkPos { x, z };
            if self.chunks.contains_key(&pos) {
                continue;
            }
            Self::validate_chunk_position(pos)?;
            if !loaded.chunk_block_entities(x, z).is_empty() {
                // No lossy NBT/type conversion in this base world seeder.
                return Err(WorldError::UnsupportedBaseBlockEntity);
            }
            let data = &base[&(x, z)];
            let mut sections = Vec::with_capacity(SECTION_COUNT);
            for section in &data.sections {
                let mut blocks = Box::new([BlockStateId::AIR; SECTION_VOLUME]);
                for (index, block) in blocks.iter_mut().enumerate() {
                    let state = BlockStateId(section.get(index));
                    if validated.insert(state) && official.block_id(state).is_none() {
                        return Err(WorldError::UnknownOfficialBlockState(state));
                    }
                    *block = state;
                }
                sections.push(self.compact_section(blocks));
            }
            let mut chunk = Chunk::new(sections.into_boxed_slice(), BTreeMap::new())?;
            chunk.uniform_biome_registry_id = Some(biome_registry_id);
            pending.push((pos, chunk));
        }
        if radius > 1 {
            self.stage_courtyard_extension(official, biome_registry_id, radius, &mut pending)?;
            pending.sort_unstable_by_key(|(pos, _)| *pos);
        }
        let count = pending.len();
        let increments = u64::try_from(count).map_err(|_| WorldError::RevisionExhausted)?;
        self.revision
            .0
            .checked_add(increments)
            .ok_or(WorldError::RevisionExhausted)?;
        for (pos, mut chunk) in pending {
            chunk.revision = self.advance_revision();
            chunk.light_wire_revision = chunk.revision;
            self.chunks.insert(pos, chunk);
            self.refresh_chunk_watchers(pos);
        }
        self.refresh_pending();
        Ok(count)
    }

    fn stage_courtyard_extension(
        &self,
        official: &crate::official::OfficialData,
        biome_registry_id: u32,
        radius: u8,
        pending: &mut Vec<(ChunkPos, Chunk)>,
    ) -> Result<(), WorldError> {
        let sections = self.courtyard_extension_sections(official)?;
        let r = i32::from(radius);
        for x in -r..=r {
            for z in -r..=r {
                if (-1..=1).contains(&x) && (-1..=1).contains(&z) {
                    continue;
                }
                let pos = ChunkPos::new(x, z);
                if self.chunks.contains_key(&pos) {
                    continue;
                }
                Self::validate_chunk_position(pos)?;
                let mut chunk = Chunk::new(sections.clone(), BTreeMap::new())?;
                chunk.uniform_biome_registry_id = Some(biome_registry_id);
                pending.push((pos, chunk));
            }
        }
        Ok(())
    }

    fn courtyard_extension_sections(
        &self,
        official: &crate::official::OfficialData,
    ) -> Result<Box<[Arc<ChunkSection>]>, WorldError> {
        // Same materials, heights and alternating global (x+z) parity as
        // the unchanged demo foundation in arrow-world/map.rs. Chunk width
        // is even, so all extension chunks share these exact two sections.
        let resolve = |name| {
            official
                .block_state_by_name(name)
                .ok_or(WorldError::InvalidFlatLayers)
        };
        let deepslate = resolve("minecraft:deepslate_bricks")?;
        let stone = resolve("minecraft:stone")?;
        let even = resolve("minecraft:stone_bricks")?;
        let odd = resolve("minecraft:polished_andesite")?;
        let layer_index = |x, y, z| {
            LocalPos::new(x, y, z)
                .and_then(LocalPos::section_block_index)
                .ok_or(WorldError::InvalidBlockPosition)
        };
        let section_index = |y| {
            LocalPos::new(0, y, 0)
                .and_then(LocalPos::section_index)
                .ok_or(WorldError::InvalidBlockPosition)
        };
        let mut foundation = Box::new([BlockStateId::AIR; SECTION_VOLUME]);
        let mut floor = Box::new([BlockStateId::AIR; SECTION_VOLUME]);
        for z in 0u8..16 {
            for x in 0u8..16 {
                foundation[layer_index(x, 62, z)?] = deepslate;
                foundation[layer_index(x, 63, z)?] = stone;
                floor[layer_index(x, 64, z)?] = if (x + z).is_multiple_of(2) { even } else { odd };
            }
        }
        let mut sections = vec![Arc::clone(&self.shared_air_section); SECTION_COUNT];
        sections[section_index(62)?] = self.compact_section(foundation);
        sections[section_index(64)?] = self.compact_section(floor);
        Ok(sections.into_boxed_slice())
    }

    fn validate_chunk_position(pos: ChunkPos) -> Result<(), WorldError> {
        if pos.x.checked_mul(16).is_none() || pos.z.checked_mul(16).is_none() {
            return Err(WorldError::InvalidChunkPosition);
        }
        Ok(())
    }

    /// Apply a real loaded persistent overlay once, during startup only.
    /// The startup persistence/official owner validates the storage key and
    /// state IDs and seeds the independently owned SaveGen from the record.
    /// This method validates the schema, coordinate and all touched state
    /// preimages before installing any section, preserving cumulative values.
    pub fn apply_chunk_delta(
        &mut self,
        record: &crate::persist::ChunkDeltaRecord,
    ) -> Result<(), WorldError> {
        if !self.restore_open {
            return Err(WorldError::StartupRestoreClosed);
        }
        if record.schema_version != crate::persist::PERSIST_SCHEMA_VERSION {
            return Err(WorldError::InvalidPersistenceSchema);
        }
        Self::validate_chunk_position(record.chunk)?;
        if self.dirty_overlay.contains_key(&record.chunk) {
            return Err(WorldError::DuplicateChunkRestore);
        }
        let chunk = self
            .chunks
            .get(&record.chunk)
            .ok_or(WorldError::UnloadedChunk)?;
        let mut replacements = BTreeMap::new();
        for (&local, &state) in &record.blocks {
            let section = local
                .section_index()
                .ok_or(WorldError::InvalidBlockPosition)?;
            let index = local
                .section_block_index()
                .ok_or(WorldError::InvalidBlockPosition)?;
            if chunk.sections[section].get(index) == state {
                continue;
            }
            if chunk.block_entities.contains_key(&local) {
                return Err(WorldError::MissingBlockEntityDisposition);
            }
            let value = replacements
                .entry(section)
                .or_insert_with(|| chunk.sections[section].as_ref().clone());
            value.set(index, state);
        }
        let changed = !replacements.is_empty();
        if changed && self.revision.0 == u64::MAX {
            return Err(WorldError::RevisionExhausted);
        }
        let revision = changed.then(|| self.advance_revision());
        let chunk = self
            .chunks
            .get_mut(&record.chunk)
            .expect("prevalidated restore chunk");
        for (section, value) in replacements {
            chunk.sections[section] = Arc::new(value);
        }
        if let Some(revision) = revision {
            chunk.revision = revision;
            chunk.light_wire_revision = revision;
        }
        self.dirty_overlay
            .insert(record.chunk, record.blocks.clone());
        if changed {
            self.refresh_chunk_watchers(record.chunk);
        } else {
            // A real overlay insertion also consumes retained payload when
            // all its block values equal the current base.
            self.refresh_resident_chunk(record.chunk);
        }
        self.refresh_pending();
        Ok(())
    }

    pub fn remove_chunk(&mut self, pos: ChunkPos) -> Option<Chunk> {
        let chunk = self.chunks.remove(&pos)?;
        self.dirty_be_positions.remove(&pos);
        for &local in chunk.block_entities().keys() {
            self.timed_block_entities
                .remove(&Self::block_entity_position(pos, local));
        }
        self.advance_revision();
        // The returned chunk may be moved into a save; its old generation
        // can never be accepted as light for a replacement.
        self.refresh_chunk_watchers(pos);
        self.refresh_pending();
        Some(chunk)
    }

    pub fn chunk(&self, pos: ChunkPos) -> Option<&Chunk> {
        self.chunks.get(&pos)
    }

    /// Authoritative read; no block entity is invented for an unloaded chunk.
    pub fn block_entity(&self, pos: BlockPos) -> Option<&BlockEntityData> {
        self.chunk(pos.chunk_pos())?
            .block_entities()
            .get(&pos.local_pos()?)
    }

    /// Deterministic catalog of the currently loaded authoritative chunks.
    pub fn loaded_chunk_positions(&self) -> Vec<ChunkPos> {
        self.chunks.keys().copied().collect()
    }

    /// Capture the current blocks for the real wire encoder. Unloaded
    /// chunks or absent/unrepresentable biome IDs are not wire snapshots.
    /// The encoder must reject the unsupported-block-entity flag rather
    /// than dropping data. No stale pre-encoded base frame is used.
    pub fn chunk_wire_snapshot(&self, pos: ChunkPos) -> Option<ChunkWireSnapshot> {
        let chunk = self.chunk(pos)?;
        let biome_registry_id = i32::try_from(chunk.uniform_biome_registry_id()?).ok()?;
        let sections = chunk
            .sections
            .iter()
            .map(|section| section.to_dense_u32())
            .collect();
        Some(ChunkWireSnapshot {
            sections,
            biome_registry_id,
            has_unsupported_block_entities: !chunk.block_entities().is_empty(),
        })
    }

    /// One buffer per validated tick/batch. Uncommitted staging does not
    /// mutate game state. This method is for the transaction owner.
    pub fn stage_tick(&mut self) -> ChunkTickStager<'_> {
        ChunkTickStager::new(self)
    }
}

impl BlockRead for WorldState {
    fn block_state(&self, pos: BlockPos) -> Option<BlockStateId> {
        self.chunk(pos.chunk_pos())?.block_state(pos.local_pos()?)
    }
}

#[cfg(test)]
mod startup_radius_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn startup_radius_preserves_courtyard_and_expands_flat_catalog() {
        let official = crate::official::OfficialData::load_from_env_or_root(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
        )
        .unwrap();
        let biome = official.biome_id("minecraft:plains").unwrap();
        // The unchanged reusable map builder is independent of the newly
        // expanded WorldState catalog and remains the legacy terrain oracle.
        let legacy = arrow_world::map::build_demo_courtyard_with_biome(
            "minecraft:plains",
            i32::try_from(biome).unwrap(),
            None,
        );
        let base = legacy.collision.chunks();
        assert_eq!(base.len(), 9);
        for radius in [1u8, 2, 16] {
            let mut world = WorldState::new(64);
            let r = i32::from(radius);
            let expected = (-r..=r)
                .flat_map(|x| (-r..=r).map(move |z| ChunkPos::new(x, z)))
                .collect::<Vec<_>>();
            assert_eq!(
                world
                    .ensure_courtyard_chunks_with_radius(&official, biome, radius)
                    .unwrap(),
                expected.len()
            );
            assert_eq!(world.loaded_chunk_positions(), expected);
            for (&(x, z), old) in base {
                let chunk = world.chunk(ChunkPos::new(x, z)).unwrap();
                assert_eq!(chunk.uniform_biome_registry_id(), Some(biome));
                assert!(chunk.block_entities().is_empty());
                for (i, section) in old.sections.iter().enumerate() {
                    let actual = chunk.section(i).unwrap();
                    for cell in 0..SECTION_VOLUME {
                        assert_eq!(actual.get(cell).0, section.get(cell));
                    }
                }
            }
            let expected_state = |name| official.block_state_by_name(name).unwrap();
            for &pos in &expected {
                if base.contains_key(&(pos.x, pos.z)) {
                    continue;
                }
                let chunk = world.chunk(pos).unwrap();
                assert_eq!(chunk.uniform_biome_registry_id(), Some(biome));
                assert!(chunk.block_entities().is_empty());
                for (local_x, y, name) in [
                    (0, 61, "minecraft:air"),
                    (0, 62, "minecraft:deepslate_bricks"),
                    (0, 63, "minecraft:stone"),
                    (0, 64, "minecraft:stone_bricks"),
                    (1, 64, "minecraft:polished_andesite"),
                    (0, 65, "minecraft:air"),
                ] {
                    let p = BlockPos::new(pos.x * 16 + local_x, y, pos.z * 16);
                    assert_eq!(world.block_state(p), Some(expected_state(name)));
                }
            }
            assert_eq!(
                world
                    .ensure_courtyard_chunks_with_radius(&official, biome, radius)
                    .unwrap(),
                0
            );
            assert_eq!(world.loaded_chunk_positions(), expected);
        }
        let mut invalid = WorldState::new(64);
        assert!(
            invalid
                .ensure_courtyard_chunks_with_radius(&official, biome, 17)
                .is_err()
        );
        assert!(invalid.loaded_chunk_positions().is_empty());
    }
}
