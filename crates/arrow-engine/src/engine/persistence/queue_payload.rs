//! Owned persistence records and exact logical payload accounting.
use crate::persist::{
    ArwChunkDeltaRecord, ChunkDeltaRecord, CoupledSaveOp, DropSaveRecord, PersistKey,
    PersistedBlockEntity, PersistedDrop, PlayerSaveRecord, SavedEffect, WorldDeltaRecord,
    WorldStorageKey,
};
use arrow_game::item::{ComponentPatchEntry, ItemStack, TextComponent};
use arrow_game::types::{BlockStateId, ConnGen, EnchantId, LocalPos, PlayerId, SaveGen};
use arrow_world::{
    arw::wal::RegionCoord,
    nbt::{TypedNbtCompound, TypedNbtList, TypedNbtValue},
};
use serde_json::Value;
use std::{collections::BTreeSet, mem::size_of};
use uuid::Uuid;

/// Metadata for the exact queued final-owned player record, not acceptance
/// evidence yet. The SaveGen and UUID must match the submitted record.
#[derive(Clone, Copy)]
pub(super) struct FinalSaveIntent {
    pub(super) player: PlayerId,
    pub(super) generation: ConnGen,
    pub(super) uuid: Uuid,
    pub(super) save_gen: SaveGen,
}

/// Only a load carries a bare key. Retry state and final-save evidence can
/// belong only to an owned save, with final evidence restricted to players.
pub(super) struct LoadCommand(pub(super) PersistKey);

pub(super) enum SaveCommand {
    Player {
        record: PlayerSaveRecord,
        final_save: Option<FinalSaveIntent>,
    },
    World {
        world: WorldStorageKey,
        delta: WorldDeltaRecord,
    },
    Coupled {
        tx_id: u64,
        ops: Vec<CoupledSaveOp>,
        final_intents: Vec<FinalSaveIntent>,
    },
}

pub(super) struct PendingSave {
    pub(super) command: SaveCommand,
    pub(super) attempts: u8,
}

pub(super) enum PendingCommand {
    Load(LoadCommand),
    Save(PendingSave),
    Compact {
        world: WorldStorageKey,
        region: RegionCoord,
    },
}

// usize::MAX is a sticky invalid measurement, not a valid payload size.
// Saturation alone could conceal corrupt ownership accounting on a later
// subtraction. Report the first arithmetic violation and preserve invalidity.
pub(super) fn gauge_add(lhs: usize, rhs: usize) -> usize {
    if lhs == usize::MAX || rhs == usize::MAX {
        return usize::MAX;
    }
    let result = lhs.saturating_add(rhs);
    if result == usize::MAX {
        tracing::error!(
            lhs,
            rhs,
            "persistence payload gauge overflow; measurement invalid"
        );
    }
    result
}

pub(super) fn gauge_sub(lhs: usize, rhs: usize) -> usize {
    if lhs == usize::MAX || rhs == usize::MAX {
        return usize::MAX;
    }
    if lhs < rhs {
        tracing::error!(
            lhs,
            rhs,
            "persistence payload gauge underflow; measurement invalid"
        );
        return usize::MAX;
    }
    lhs.saturating_sub(rhs)
}

pub(super) fn gauge_mul(count: usize, row: usize) -> usize {
    if count == usize::MAX || row == usize::MAX {
        return usize::MAX;
    }
    let result = count.saturating_mul(row);
    if result == usize::MAX {
        tracing::error!(
            count,
            row,
            "persistence payload gauge overflow; measurement invalid"
        );
    }
    result
}

// Logical owned record payload, excluding allocator slack, collection
// node metadata, retry/index bookkeeping and any live unsnapshotted world
// state. Fixed scalars/inline enum values are already in size_of of the
// owning row. serde_json uses the actual normal inline-number representation
// in this workspace; nested object/array entries and UTF-8 strings are charged.
fn json_extra_bytes(value: &Value) -> usize {
    let mut bytes = 0;
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        match value {
            Value::String(text) => bytes = gauge_add(bytes, text.len()),
            Value::Array(values) => {
                bytes = gauge_add(bytes, gauge_mul(values.len(), size_of::<Value>()));
                pending.extend(values);
            }
            Value::Object(values) => {
                for (key, child) in values {
                    bytes = gauge_add(
                        bytes,
                        gauge_add(size_of::<String>() + size_of::<Value>(), key.len()),
                    );
                    pending.push(child);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
    bytes
}

fn item_extra_bytes(stack: &ItemStack) -> usize {
    let components = &stack.components;
    let name = match &components.custom_name {
        ComponentPatchEntry::Add(TextComponent::Plain(text)) => text.len(),
        ComponentPatchEntry::Add(TextComponent::Json(value)) => json_extra_bytes(value),
        ComponentPatchEntry::Inherit | ComponentPatchEntry::Remove => 0,
    };
    let enchantments = match &components.enchantments {
        ComponentPatchEntry::Add(levels) => {
            gauge_mul(levels.0.len(), size_of::<EnchantId>() + size_of::<u16>())
        }
        ComponentPatchEntry::Inherit | ComponentPatchEntry::Remove => 0,
    };
    components
        .unknown_raw
        .iter()
        .fold(gauge_add(name, enchantments), |bytes, (key, value)| {
            let row = gauge_add(size_of::<String>() + size_of::<Value>(), key.len());
            gauge_add(bytes, gauge_add(row, json_extra_bytes(value)))
        })
}

pub(super) type RegionKey = (WorldStorageKey, RegionCoord);
pub(super) use crate::persist::MAX_OPS;

fn player_bytes(record: &PlayerSaveRecord) -> usize {
    let base = gauge_add(
        size_of::<PlayerSaveRecord>(),
        gauge_mul(record.effects.len(), size_of::<SavedEffect>()),
    );
    let base = gauge_add(
        base,
        record.cursor_item.as_deref().map_or(0, |stack| {
            gauge_add(size_of::<ItemStack>(), item_extra_bytes(stack))
        }),
    );
    record.slots.values().fold(base, |bytes, stack| {
        gauge_add(
            bytes,
            gauge_add(
                size_of::<u8>() + size_of::<ItemStack>(),
                item_extra_bytes(stack),
            ),
        )
    })
}
fn drops_bytes(record: &DropSaveRecord) -> usize {
    record
        .drops
        .iter()
        .fold(size_of::<DropSaveRecord>(), |bytes, drop| {
            gauge_add(
                bytes,
                gauge_add(size_of::<PersistedDrop>(), item_extra_bytes(&drop.item)),
            )
        })
}
fn block_bytes(record: &ChunkDeltaRecord) -> usize {
    gauge_add(
        size_of::<ChunkDeltaRecord>(),
        gauge_mul(
            record.blocks.len(),
            size_of::<LocalPos>() + size_of::<BlockStateId>(),
        ),
    )
}
fn nbt_extra(compound: &TypedNbtCompound) -> usize {
    compound.iter().fold(0, |n, (key, value)| {
        gauge_add(
            n,
            gauge_add(
                size_of::<String>() + size_of::<TypedNbtValue>() + key.len(),
                nbt_value_extra(value),
            ),
        )
    })
}
fn vec_bytes<T>(values: &[T]) -> usize {
    gauge_mul(values.len(), size_of::<T>())
}
fn nested_bytes<T>(values: &[T], extra: impl Fn(&T) -> usize) -> usize {
    values
        .iter()
        .fold(vec_bytes(values), |n, value| gauge_add(n, extra(value)))
}
fn nbt_value_extra(value: &TypedNbtValue) -> usize {
    use TypedNbtValue as V;
    match value {
        V::Byte(_) | V::Short(_) | V::Int(_) | V::Long(_) | V::FloatBits(_) | V::DoubleBits(_) => 0,
        V::ByteArray(v) => vec_bytes(v),
        V::IntArray(v) => vec_bytes(v),
        V::LongArray(v) => vec_bytes(v),
        V::String(v) => v.len(),
        V::List(v) => nbt_list_extra(v),
        V::Compound(v) => nbt_extra(v),
    }
}
fn nbt_list_extra(value: &TypedNbtList) -> usize {
    use TypedNbtList as L;
    match value {
        L::Empty => 0,
        L::Byte(v) => vec_bytes(v),
        L::Short(v) => vec_bytes(v),
        L::Int(v) => vec_bytes(v),
        L::Long(v) => vec_bytes(v),
        L::FloatBits(v) => vec_bytes(v),
        L::DoubleBits(v) => vec_bytes(v),
        L::ByteArray(v) => nested_bytes(v, |row| vec_bytes(row)),
        L::IntArray(v) => nested_bytes(v, |row| vec_bytes(row)),
        L::LongArray(v) => nested_bytes(v, |row| vec_bytes(row)),
        L::String(v) => nested_bytes(v, String::len),
        L::List(v) => nested_bytes(v, nbt_list_extra),
        L::Compound(v) => nested_bytes(v, nbt_extra),
    }
}
fn be_extra(record: &PersistedBlockEntity) -> usize {
    let slots = record.container.as_ref().map_or(0, |container| {
        container.slots.values().fold(0, |bytes, stack| {
            gauge_add(
                bytes,
                gauge_add(
                    size_of::<usize>() + size_of::<ItemStack>(),
                    item_extra_bytes(stack),
                ),
            )
        })
    });
    gauge_add(gauge_add(record.kind.len(), nbt_extra(&record.nbt)), slots)
}
fn arw_bytes(record: &ArwChunkDeltaRecord) -> usize {
    let base = gauge_add(
        size_of::<ArwChunkDeltaRecord>(),
        gauge_mul(
            record.blocks.len(),
            size_of::<LocalPos>() + size_of::<BlockStateId>(),
        ),
    );
    record.block_entities.values().fold(base, |bytes, record| {
        gauge_add(
            bytes,
            gauge_add(
                size_of::<LocalPos>() + size_of::<Option<PersistedBlockEntity>>(),
                record.as_ref().map_or(0, be_extra),
            ),
        )
    })
}
fn world_bytes(world: &WorldStorageKey) -> usize {
    gauge_add(size_of::<WorldStorageKey>(), world.as_str().len())
}

impl SaveCommand {
    pub(super) fn retained_payload_bytes(&self) -> usize {
        match self {
            Self::Player { record, .. } => player_bytes(record),
            Self::World { world, delta } => gauge_add(
                world_bytes(world),
                match delta {
                    WorldDeltaRecord::Chunk(record) => block_bytes(record),
                    WorldDeltaRecord::Drops(record) => drops_bytes(record),
                },
            ),
            Self::Coupled { ops, .. } => ops.iter().fold(size_of::<u64>(), |bytes, op| {
                gauge_add(
                    bytes,
                    match op {
                        CoupledSaveOp::Player(record) => player_bytes(record),
                        CoupledSaveOp::Chunk { world, record } => {
                            gauge_add(world_bytes(world), block_bytes(record))
                        }
                        CoupledSaveOp::Drops { world, record } => {
                            gauge_add(world_bytes(world), drops_bytes(record))
                        }
                        CoupledSaveOp::ArwChunk { world, record } => {
                            gauge_add(world_bytes(world), arw_bytes(record))
                        }
                    },
                )
            }),
        }
    }

    pub(super) fn single_info(&self) -> Option<(PersistKey, SaveGen)> {
        match self {
            Self::Player { record, .. } => Some((PersistKey::Player(record.uuid), record.save_gen)),
            Self::World {
                world,
                delta: WorldDeltaRecord::Chunk(record),
            } => Some((
                PersistKey::Chunk {
                    world: world.clone(),
                    chunk: record.chunk,
                },
                record.save_gen,
            )),
            Self::World {
                world,
                delta: WorldDeltaRecord::Drops(record),
            } => Some((
                PersistKey::Drops {
                    world: world.clone(),
                },
                record.save_gen,
            )),
            Self::Coupled { .. } => None,
        }
    }
    pub(super) fn infos(&self) -> Vec<(PersistKey, SaveGen)> {
        match self {
            Self::Coupled { ops, .. } => ops.iter().map(coupled_info).collect(),
            _ => self.single_info().into_iter().collect(),
        }
    }
    pub(super) fn is_final(&self) -> bool {
        matches!(
            self,
            Self::Player {
                final_save: Some(_),
                ..
            } | Self::Coupled { .. }
        )
    }
    pub(super) fn valid_coupled(&self) -> bool {
        match self {
            Self::Coupled { tx_id, ops, .. } => {
                *tx_id != 0
                    && !ops.is_empty()
                    && ops.len() <= MAX_OPS
                    && ops
                        .iter()
                        .map(|op| coupled_info(op).0)
                        .collect::<BTreeSet<_>>()
                        .len()
                        == ops.len()
            }
            _ => true,
        }
    }
}

pub(super) fn coupled_info(op: &CoupledSaveOp) -> (PersistKey, SaveGen) {
    match op {
        CoupledSaveOp::Player(r) => (PersistKey::Player(r.uuid), r.save_gen),
        CoupledSaveOp::Chunk { world, record } => (
            PersistKey::Chunk {
                world: world.clone(),
                chunk: record.chunk,
            },
            record.save_gen,
        ),
        CoupledSaveOp::ArwChunk { world, record } => (
            PersistKey::Chunk {
                world: world.clone(),
                chunk: record.chunk,
            },
            record.save_gen,
        ),
        CoupledSaveOp::Drops { world, record } => (
            PersistKey::Drops {
                world: world.clone(),
            },
            record.save_gen,
        ),
    }
}

impl PendingSave {
    pub(super) fn new(command: SaveCommand) -> Self {
        Self {
            command,
            attempts: 0,
        }
    }
}

impl PendingCommand {
    pub(super) fn retained_payload_bytes(&self) -> usize {
        match self {
            Self::Save(save) => save.command.retained_payload_bytes(),
            Self::Load(_) | Self::Compact { .. } => 0,
        }
    }
    pub(super) fn keys(&self) -> BTreeSet<PersistKey> {
        match self {
            Self::Load(LoadCommand(key)) => BTreeSet::from([key.clone()]),
            Self::Save(save) => save
                .command
                .infos()
                .into_iter()
                .map(|(key, _)| key)
                .collect(),
            Self::Compact { .. } => BTreeSet::new(),
        }
    }
    pub(super) fn regions(&self) -> BTreeSet<RegionKey> {
        match self {
            Self::Save(PendingSave {
                command: SaveCommand::Coupled { ops, .. },
                ..
            }) => ops
                .iter()
                .filter_map(|op| {
                    if let CoupledSaveOp::ArwChunk { world, record } = op {
                        Some((
                            world.clone(),
                            RegionCoord::from_chunk(record.chunk.x, record.chunk.z),
                        ))
                    } else {
                        None
                    }
                })
                .collect(),
            Self::Compact { world, region } => BTreeSet::from([(world.clone(), *region)]),
            _ => BTreeSet::new(),
        }
    }
    pub(super) fn save_info(&self) -> Option<(PersistKey, SaveGen)> {
        match self {
            Self::Save(save) => save.command.single_info(),
            _ => None,
        }
    }
}

/// This wrapper is created only after the actual worker queue accepts the
/// exact final record. It is not a durable-write acknowledgement.
pub(super) struct FinalAccepted(pub(super) FinalSaveIntent);
