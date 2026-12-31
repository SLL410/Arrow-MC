use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use arrow_game::types::{BlockPos, BlockStateId, ChunkPos, LocalPos};

use super::{BlockEntityData, ChunkSection, WorldError, WorldState};

#[derive(Debug)]
struct StagedSection {
    value: ChunkSection,
    changed: BTreeSet<usize>,
}

/// Work actually applied by the low-level state owner. This is NOT a
/// CommitReceipt; only the transaction executor may issue one.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StagedWorldChange {
    pub blocks_changed: usize,
    pub block_entities_changed: usize,
    pub chunks_changed: usize,
}

/// One tick/batch's section buffers. The transaction executor stages only
/// validated operations. Dropping this buffer never changes world contents.
pub struct ChunkTickStager<'a> {
    world: &'a mut WorldState,
    sections: BTreeMap<(ChunkPos, usize), StagedSection>,
    entities: BTreeMap<(ChunkPos, LocalPos), Option<BlockEntityData>>,
    failure: Option<WorldError>,
}

impl<'a> ChunkTickStager<'a> {
    pub(super) fn new(world: &'a mut WorldState) -> Self {
        Self { world, sections: BTreeMap::new(), entities: BTreeMap::new(), failure: None }
    }

    fn fail<T>(&mut self, error: WorldError) -> Result<T, WorldError> {
        self.failure = Some(error);
        Err(error)
    }

    pub fn set_block(&mut self, pos: BlockPos, state: BlockStateId) -> Result<(), WorldError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        let Some(local) = pos.local_pos() else {
            return self.fail(WorldError::InvalidBlockPosition);
        };
        let (Some(section), Some(index)) = (local.section_index(), local.section_block_index()) else {
            return self.fail(WorldError::InvalidBlockPosition);
        };
        let chunk_pos = pos.chunk_pos();
        let Some(chunk) = self.world.chunks.get(&chunk_pos) else {
            return self.fail(WorldError::UnloadedChunk);
        };
        let original = &chunk.sections[section];
        let key = (chunk_pos, section);
        let original_state = original.blocks()[index];

        if let Some(staged) = self.sections.get_mut(&key) {
            staged.value.set(index, state);
            if state == original_state {
                staged.changed.remove(&index);
            } else {
                staged.changed.insert(index);
            }
        } else if state != original_state {
            let mut value = original.as_ref().clone();
            self.world.metrics.sections_cloned_tick += 1;
            value.set(index, state);
            self.sections.insert(key, StagedSection { value, changed: BTreeSet::from([index]) });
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

    /// Fail closed if the planner did not declare the disposition of a BE at
    /// a block whose state changes. This avoids inferring BE type from IDs.
    fn check_block_entities(&self) -> Result<(), WorldError> {
        for ((chunk_pos, section), staged) in &self.sections {
            let chunk = &self.world.chunks[chunk_pos];
            for local in chunk.block_entities.keys() {
                if local.section_index() == Some(*section)
                    && local.section_block_index().is_some_and(|i| staged.changed.contains(&i))
                    && !self.entities.contains_key(&(*chunk_pos, *local))
                {
                    return Err(WorldError::MissingBlockEntityDisposition);
                }
            }
        }
        Ok(())
    }

    /// Commit the staged section replacements and BE changes together. All
    /// checks occur before replacing any Arc; an earlier staging error poisons
    /// this batch. Publishing and receipt issuance are external responsibilities.
    pub fn commit(self) -> Result<StagedWorldChange, WorldError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        self.check_block_entities()?;
        let mut change = StagedWorldChange::default();
        let mut touched = BTreeSet::new();
        for ((chunk_pos, _), staged) in &self.sections {
            if !staged.changed.is_empty() { touched.insert(*chunk_pos); }
        }
        for ((chunk_pos, local), desired) in &self.entities {
            if self.world.chunks[chunk_pos].block_entities.get(local) != desired.as_ref() {
                touched.insert(*chunk_pos);
            }
        }
        let increments = u64::try_from(touched.len()).map_err(|_| WorldError::RevisionExhausted)?;
        self.world.revision.0.checked_add(increments).ok_or(WorldError::RevisionExhausted)?;

        for ((chunk_pos, section), staged) in self.sections {
            if staged.changed.is_empty() {
                continue;
            }
            let chunk = self.world.chunks.get_mut(&chunk_pos).expect("validated staged chunk");
            chunk.sections[section] = Arc::new(staged.value);
            change.blocks_changed += staged.changed.len();
        }

        for ((chunk_pos, local), desired) in self.entities {
            let chunk = self.world.chunks.get_mut(&chunk_pos).expect("validated staged chunk");
            if chunk.block_entities.get(&local) == desired.as_ref() {
                continue;
            }
            match desired {
                Some(data) => { chunk.block_entities.insert(local, data); }
                None => { chunk.block_entities.remove(&local); }
            }
            change.block_entities_changed += 1;
        }

        for &chunk_pos in &touched {
            let revision = self.world.advance_revision();
            let chunk = self.world.chunks.get_mut(&chunk_pos).expect("validated touched chunk");
            chunk.revision = revision;
        }
        change.chunks_changed = touched.len();
        self.world.metrics.blocks_changed_tick += change.blocks_changed;
        self.world.refresh_pending();
        Ok(change)
    }
}
