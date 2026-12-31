use std::collections::BTreeSet;

use super::{BlockPos, ChunkPos, EntityId, PlayerId};

/// The declared spatial and state-owner write set; not a copy of game state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Footprint {
    chunks: BTreeSet<ChunkPos>,
    blocks: BTreeSet<BlockPos>,
    players: BTreeSet<PlayerId>,
    entities: BTreeSet<EntityId>,
}

impl Footprint {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_chunk(&mut self, pos: ChunkPos) {
        self.chunks.insert(pos);
    }

    pub fn record_block(&mut self, pos: BlockPos) {
        self.record_chunk(pos.chunk_pos());
        self.blocks.insert(pos);
    }

    pub fn record_player(&mut self, id: PlayerId) {
        self.players.insert(id);
    }

    /// A slot of the single entity owner. Entity generation is separately validated.
    pub fn record_entity(&mut self, id: EntityId) {
        self.entities.insert(id);
    }

    pub fn merge(&mut self, other: &Self) {
        self.chunks.extend(other.chunks.iter().copied());
        self.blocks.extend(other.blocks.iter().copied());
        self.players.extend(other.players.iter().copied());
        self.entities.extend(other.entities.iter().copied());
    }

    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
            && self.blocks.is_empty()
            && self.players.is_empty()
            && self.entities.is_empty()
    }

    pub fn contains_chunk(&self, pos: ChunkPos) -> bool {
        self.chunks.contains(&pos)
    }

    pub fn contains_block(&self, pos: BlockPos) -> bool {
        self.blocks.contains(&pos)
    }

    pub fn contains_player(&self, id: PlayerId) -> bool {
        self.players.contains(&id)
    }

    pub fn contains_entity(&self, id: EntityId) -> bool {
        self.entities.contains(&id)
    }

    pub fn chunks(&self) -> &BTreeSet<ChunkPos> {
        &self.chunks
    }

    pub fn blocks(&self) -> &BTreeSet<BlockPos> {
        &self.blocks
    }

    pub fn players(&self) -> &BTreeSet<PlayerId> {
        &self.players
    }

    pub fn entities(&self) -> &BTreeSet<EntityId> {
        &self.entities
    }
}
