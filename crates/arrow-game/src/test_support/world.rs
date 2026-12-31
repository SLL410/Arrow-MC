//! Explicitly populated world and immutable data facts for pure-rule contracts.

use std::collections::BTreeMap;

use crate::types::{
    BlockEntityGen, BlockId, BlockPos, BlockRead, BlockStateId, ItemId, ItemRead, ToolInfo,
    ToolKind, ToolTier,
};

#[derive(Clone, Copy)]
pub struct MemoryBlockFacts {
    pub block: BlockId,
    pub hardness: f32,
    pub preferred_tool: Option<ToolKind>,
    pub required_tier: Option<ToolTier>,
}

#[derive(Clone, Copy)]
pub struct MemoryItemFacts {
    pub max_stack: u16,
    pub max_damage: Option<u32>,
    pub tool: Option<ToolInfo>,
}

#[derive(Default)]
pub struct MemoryWorld {
    blocks: BTreeMap<BlockPos, BlockStateId>,
    block_entity_generations: BTreeMap<BlockPos, BlockEntityGen>,
    block_facts: BTreeMap<BlockStateId, MemoryBlockFacts>,
    item_facts: BTreeMap<ItemId, MemoryItemFacts>,
}

impl MemoryWorld {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn put_block(&mut self, pos: BlockPos, state: BlockStateId) -> Option<BlockStateId> {
        self.blocks.insert(pos, state)
    }

    pub fn put_block_entity_generation(&mut self, pos: BlockPos, generation: BlockEntityGen) {
        self.block_entity_generations.insert(pos, generation);
    }

    pub fn block_entity_generation(&self, pos: BlockPos) -> Option<BlockEntityGen> {
        self.block_entity_generations.get(&pos).copied()
    }

    pub fn put_block_facts(&mut self, state: BlockStateId, facts: MemoryBlockFacts) {
        self.block_facts.insert(state, facts);
    }

    pub fn put_item_facts(&mut self, item: ItemId, facts: MemoryItemFacts) {
        self.item_facts.insert(item, facts);
    }
}

impl BlockRead for MemoryWorld {
    fn block_state(&self, pos: BlockPos) -> Option<BlockStateId> {
        self.blocks.get(&pos).copied()
    }
}

impl ItemRead for MemoryWorld {
    fn tool_info(&self, item: ItemId) -> Option<ToolInfo> {
        self.item_facts.get(&item)?.tool
    }

    fn max_stack_size(&self, item: ItemId) -> Option<u16> {
        Some(self.item_facts.get(&item)?.max_stack)
    }

    fn max_damage(&self, item: ItemId) -> Option<u32> {
        self.item_facts.get(&item)?.max_damage
    }

    fn block_id(&self, state: BlockStateId) -> Option<BlockId> {
        Some(self.block_facts.get(&state)?.block)
    }

    fn block_hardness(&self, state: BlockStateId) -> Option<f32> {
        Some(self.block_facts.get(&state)?.hardness)
    }

    fn block_preferred_tool(&self, state: BlockStateId) -> Option<ToolKind> {
        self.block_facts.get(&state)?.preferred_tool
    }

    fn block_required_tier(&self, state: BlockStateId) -> Option<ToolTier> {
        self.block_facts.get(&state)?.required_tier
    }
}
