use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use arrow_game::change::CommitMint;
use arrow_game::item::ItemStack;
use arrow_game::types::{BlockPos, BlockStateId, ChunkPos, ChunkRev, LocalPos, WorldRev};
use arrow_world::nbt::TypedNbtValue;

use super::spatial::PreparedSpatial;
use super::{BlockEntityData, ChunkSection, SpatialChange, WorldError, WorldState};

#[derive(Debug)]
struct StagedSection {
    value: ChunkSection,
    changed: BTreeSet<LocalPos>,
}

/// Work actually applied by the low-level state owner. This is NOT a
/// CommitReceipt; only the transaction executor may issue one.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StagedWorldChange {
    pub blocks_changed: usize,
    pub block_entities_changed: usize,
    /// Actually changed BE records, including removals, in BlockPos order.
    pub changed_block_entities: Vec<BlockPos>,
    pub chunks_changed: usize,
}

/// One tick/batch's section buffers. The transaction executor stages only
/// validated operations. Dropping this buffer never changes world contents.
pub struct ChunkTickStager<'a> {
    world: &'a mut WorldState,
    sections: BTreeMap<(ChunkPos, usize), StagedSection>,
    entities: BTreeMap<(ChunkPos, LocalPos), Option<BlockEntityData>>,
    spatial_changes: Vec<SpatialChange>,
    failure: Option<WorldError>,
}

impl<'a> ChunkTickStager<'a> {
    pub(super) fn new(world: &'a mut WorldState) -> Self {
        Self {
            world,
            sections: BTreeMap::new(),
            entities: BTreeMap::new(),
            spatial_changes: Vec::new(),
            failure: None,
        }
    }

    fn fail<T>(&mut self, error: WorldError) -> Result<T, WorldError> {
        self.failure = Some(error);
        Err(error)
    }

    pub fn is_loaded(&self, chunk: ChunkPos) -> bool {
        self.world.chunks.contains_key(&chunk)
    }

    pub fn set_block(&mut self, pos: BlockPos, state: BlockStateId) -> Result<(), WorldError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        let Some(local) = pos.local_pos() else {
            return self.fail(WorldError::InvalidBlockPosition);
        };
        let (Some(section), Some(index)) = (local.section_index(), local.section_block_index())
        else {
            return self.fail(WorldError::InvalidBlockPosition);
        };
        let chunk_pos = pos.chunk_pos();
        let Some(chunk) = self.world.chunks.get(&chunk_pos) else {
            return self.fail(WorldError::UnloadedChunk);
        };
        let original = &chunk.sections[section];
        let key = (chunk_pos, section);
        let original_state = original.get(index);

        if let Some(staged) = self.sections.get_mut(&key) {
            staged.value.set(index, state);
            if state == original_state {
                staged.changed.remove(&local);
            } else {
                staged.changed.insert(local);
            }
        } else if state != original_state {
            let mut value = original.as_ref().clone();
            self.world.metrics.sections_cloned_tick += 1;
            value.set(index, state);
            self.sections.insert(
                key,
                StagedSection {
                    value,
                    changed: BTreeSet::from([local]),
                },
            );
        }
        Ok(())
    }

    /// Explicit desired BE state. The transaction planner supplies the
    /// validated generation (or None to remove). To retain an existing BE
    /// during a block-state-only change, supply its unchanged record.
    pub fn set_block_entity(
        &mut self,
        pos: BlockPos,
        data: Option<BlockEntityData>,
    ) -> Result<(), WorldError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        let Some(local) = pos.local_pos() else {
            return self.fail(WorldError::InvalidBlockPosition);
        };
        if local.section_block_index().is_none() {
            return self.fail(WorldError::InvalidBlockPosition);
        }
        let chunk_pos = pos.chunk_pos();
        if !self.world.chunks.contains_key(&chunk_pos) {
            return self.fail(WorldError::UnloadedChunk);
        }
        self.entities.insert((chunk_pos, local), data);
        Ok(())
    }

    /// Read the actual candidate block, not the old live value after staging.
    pub(crate) fn block_state(&self, pos: BlockPos) -> Option<BlockStateId> {
        let local = pos.local_pos()?;
        let section = local.section_index()?;
        let index = local.section_block_index()?;
        match self.sections.get(&(pos.chunk_pos(), section)) {
            Some(staged) => Some(staged.value.get(index)),
            None => self.world.chunk(pos.chunk_pos())?.block_state(local),
        }
    }

    /// Read the staged disposition first, including a staged removal.
    pub fn block_entity(&self, pos: BlockPos) -> Option<&BlockEntityData> {
        let local = pos.local_pos()?;
        match self.entities.get(&(pos.chunk_pos(), local)) {
            Some(desired) => desired.as_ref(),
            None => self.world.block_entity(pos),
        }
    }

    /// Apply an exact container preimage-approved slot edit to the candidate
    /// BE only. Dropping or failing this stage never changes live contents,
    /// generation, or revision. The existing prepare path marks real BE
    /// differences as touched chunks, not synthetic terrain edits.
    pub fn set_container_slot(
        &mut self,
        pos: BlockPos,
        slot: usize,
        item: Option<ItemStack>,
    ) -> Result<bool, WorldError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        let Some(local) = pos.local_pos() else {
            return self.fail(WorldError::InvalidBlockPosition);
        };
        let chunk_pos = pos.chunk_pos();
        if !self.world.chunks.contains_key(&chunk_pos) {
            return self.fail(WorldError::UnloadedChunk);
        }
        let key = (chunk_pos, local);
        if let Some(desired) = self.entities.get_mut(&key) {
            let result = match desired.as_mut() {
                Some(data) => data.set_container_slot(slot, item),
                None => Err(WorldError::MissingBlockEntity),
            };
            return match result {
                Ok(changed) => Ok(changed),
                Err(error) => self.fail(error),
            };
        }
        let Some(current) = self.world.block_entity(pos) else {
            return self.fail(WorldError::MissingBlockEntity);
        };
        match current.container_slot_would_change(slot, item.as_ref()) {
            Ok(false) => return Ok(false),
            Ok(true) => {}
            Err(error) => return self.fail(error),
        }
        let mut data = current.clone();
        match data.set_container_slot(slot, item) {
            Ok(true) => {
                self.entities.insert(key, Some(data));
                Ok(true)
            }
            Ok(false) => Ok(false),
            Err(error) => self.fail(error),
        }
    }

    /// Edit the typed NBT candidate without cloning an untouched live BE for
    /// a no-op. A staged removal never falls back to the old live record.
    pub fn set_block_entity_field(
        &mut self,
        pos: BlockPos,
        key: String,
        value: Option<TypedNbtValue>,
    ) -> Result<bool, WorldError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        let Some(local) = pos.local_pos() else {
            return self.fail(WorldError::InvalidBlockPosition);
        };
        let chunk_pos = pos.chunk_pos();
        if !self.world.chunks.contains_key(&chunk_pos) {
            return self.fail(WorldError::UnloadedChunk);
        }
        let slot = (chunk_pos, local);
        if let Some(desired) = self.entities.get_mut(&slot) {
            let Some(data) = desired.as_mut() else {
                return self.fail(WorldError::MissingBlockEntity);
            };
            if data.nbt.get(&key) == value.as_ref() {
                return Ok(false);
            }
            match value {
                Some(value) => {
                    data.nbt.insert(key, value);
                }
                None => {
                    data.nbt.remove(&key);
                }
            }
            return Ok(true);
        }
        let Some(current) = self.world.block_entity(pos) else {
            return self.fail(WorldError::MissingBlockEntity);
        };
        if current.nbt.get(&key) == value.as_ref() {
            return Ok(false);
        }
        let mut data = current.clone();
        match value {
            Some(value) => {
                data.nbt.insert(key, value);
            }
            None => {
                data.nbt.remove(&key);
            }
        }
        self.entities.insert(slot, Some(data));
        Ok(true)
    }

    /// Append a narrow owner-provided index edit. The entire ordered batch
    /// is checked on touched buckets during prepare, not on live index state.
    pub fn stage_spatial_change(&mut self, change: SpatialChange) -> Result<(), WorldError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        self.spatial_changes.push(change);
        Ok(())
    }

    /// Fail closed if the planner did not declare the disposition of a BE at
    /// a block whose state changes. This avoids inferring BE type from IDs.
    fn check_block_entities(&self) -> Result<(), WorldError> {
        for ((chunk_pos, section), staged) in &self.sections {
            let chunk = &self.world.chunks[chunk_pos];
            for local in chunk.block_entities.keys() {
                if local.section_index() == Some(*section)
                    && staged.changed.contains(local)
                    && !self.entities.contains_key(&(*chunk_pos, *local))
                {
                    return Err(WorldError::MissingBlockEntityDisposition);
                }
            }
        }
        Ok(())
    }

    /// Check all touched block/BE/revision/index preimages and build
    /// move-only replacements before any live game state installation.
    pub fn prepare(self) -> Result<PreparedWorldAndSpatial<'a>, WorldError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        self.check_block_entities()?;
        let spatial = self
            .world
            .spatial
            .prepare_changes(&self.spatial_changes)
            .map_err(WorldError::Spatial)?;

        let mut touched = BTreeSet::new();
        let mut wire_changed = BTreeSet::new();
        let mut change = StagedWorldChange::default();
        let mut sections = BTreeMap::new();
        let mut overlay: BTreeMap<ChunkPos, BTreeMap<LocalPos, BlockStateId>> = BTreeMap::new();
        for ((chunk_pos, section), staged) in self.sections {
            if staged.changed.is_empty() {
                continue;
            }
            let updates = overlay.entry(chunk_pos).or_default();
            for local in &staged.changed {
                let index = local
                    .section_block_index()
                    .ok_or(WorldError::InvalidBlockPosition)?;
                updates.insert(*local, staged.value.get(index));
            }
            change.blocks_changed += staged.changed.len();
            touched.insert(chunk_pos);
            wire_changed.insert(chunk_pos);
            sections.insert((chunk_pos, section), Arc::new(staged.value));
        }
        let mut entities = BTreeMap::new();
        for ((chunk_pos, local), desired) in self.entities {
            let current = self.world.chunks[&chunk_pos].block_entities.get(&local);
            if current != desired.as_ref() {
                // The wire projection sends an empty tag for containers.
                // Inventory and timer edits remain durable, while section
                // changes (including a lit block transition) invalidate above.
                let same_projection =
                    current
                        .zip(desired.as_ref())
                        .is_some_and(|(before, after)| {
                            before.kind == after.kind
                                && before.r#gen == after.r#gen
                                && before.container().is_some()
                                && after.container().is_some()
                        });
                if !same_projection {
                    wire_changed.insert(chunk_pos);
                }
                change.block_entities_changed += 1;
                change
                    .changed_block_entities
                    .push(WorldState::block_entity_position(chunk_pos, local));
                touched.insert(chunk_pos);
                entities.insert((chunk_pos, local), desired);
            }
        }

        change.changed_block_entities.sort_unstable();

        // Each committed live BE generation must remain below or equal to
        // the actual session revision after this commit, even if replacing an
        // imported high-generation record. Cross-restart authority is separate.
        let generation_floor = entities
            .values()
            .flatten()
            .map(|data| data.r#gen.0.saturating_sub(1))
            .max()
            .unwrap_or(0);
        let mut world_revision = self.world.revision.0.max(generation_floor);
        let mut revisions = BTreeMap::new();
        for chunk_pos in touched {
            world_revision = world_revision
                .checked_add(1)
                .ok_or(WorldError::RevisionExhausted)?;
            revisions.insert(
                chunk_pos,
                (ChunkRev(world_revision), wire_changed.contains(&chunk_pos)),
            );
        }
        change.chunks_changed = revisions.len();
        Ok(PreparedWorldAndSpatial {
            world: self.world,
            sections,
            entities,
            overlay,
            revisions,
            world_revision: WorldRev(world_revision),
            spatial,
            change,
        })
    }
}

/// A validated, move-only set of touched-section/entity/index replacements.
/// The exclusive world borrow is retained until commit or drop. Only the
/// real change transaction executor can supply a CommitMint.
pub struct PreparedWorldAndSpatial<'a> {
    world: &'a mut WorldState,
    sections: BTreeMap<(ChunkPos, usize), Arc<ChunkSection>>,
    entities: BTreeMap<(ChunkPos, LocalPos), Option<BlockEntityData>>,
    overlay: BTreeMap<ChunkPos, BTreeMap<LocalPos, BlockStateId>>,
    revisions: BTreeMap<ChunkPos, (ChunkRev, bool)>,
    world_revision: WorldRev,
    spatial: PreparedSpatial,
    change: StagedWorldChange,
}

impl PreparedWorldAndSpatial<'_> {
    /// No fallible validation or decisions remain; the sealed capability
    /// authorizes installing this particular prepared state.
    pub fn commit(self, _mint: &CommitMint) -> StagedWorldChange {
        for ((pos, section), value) in self.sections {
            let chunk = self
                .world
                .chunks
                .get_mut(&pos)
                .expect("prepared loaded chunk");
            chunk.sections[section] = value;
        }
        for ((pos, local), desired) in self.entities {
            let block_pos = WorldState::block_entity_position(pos, local);
            let generation = desired.as_ref().map(|data| data.r#gen.0);
            let timed = desired
                .as_ref()
                .is_some_and(WorldState::is_timed_block_entity);
            let chunk = self
                .world
                .chunks
                .get_mut(&pos)
                .expect("prepared loaded chunk");
            match desired {
                Some(data) => {
                    chunk.block_entities.insert(local, data);
                }
                None => {
                    chunk.block_entities.remove(&local);
                }
            }
            if let Some(generation) = generation {
                self.world.seed_be_gen_high_water(generation);
            }
            self.world.update_timed_block_entity(block_pos, timed);
            self.world.mark_committed_be_position(pos, local);
        }
        for (pos, updates) in self.overlay {
            self.world
                .dirty_overlay
                .entry(pos)
                .or_default()
                .extend(updates);
        }
        for (pos, (rev, wire_changed)) in self.revisions {
            let chunk = self
                .world
                .chunks
                .get_mut(&pos)
                .expect("prepared loaded chunk");
            chunk.revision = rev;
            if wire_changed {
                chunk.light_wire_revision = rev;
            }
            self.world.refresh_chunk_watchers_for(pos, wire_changed);
        }
        self.world.revision = self.world_revision;
        self.spatial.install(&mut self.world.spatial);
        self.world.metrics.blocks_changed_tick += self.change.blocks_changed;
        self.world.finish_startup_restore();
        self.world.refresh_pending();
        self.change
    }
}
