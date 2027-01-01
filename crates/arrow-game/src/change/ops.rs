use crate::item::{ItemStack, SlotIndex};
use crate::types::{
    BlockEntityGen, BlockPos, BlockStateId, ChunkPos, ConnGen, EntityKey, Footprint, GameMode,
    InventoryRev, MobEffectId, PlayerId, Rotation, Vec3d,
};
use arrow_world::nbt::{TypedNbtCompound, TypedNbtValue};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MutationCause {
    PlayerAction,
    Command,
    Tick,
    Sdk,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Precondition {
    BlockStateIs {
        pos: BlockPos,
        expected: BlockStateId,
    },
    BlockEntityGenIs {
        pos: BlockPos,
        expected: BlockEntityGen,
    },
    BlockEntityFieldIs {
        pos: BlockPos,
        key: String,
        expected: Option<TypedNbtValue>,
    },
    ContainerRevIs {
        pos: BlockPos,
        expected: u64,
    },
    ContainerSlotIs {
        pos: BlockPos,
        slot: usize,
        expected: Option<ItemStack>,
    },
    InventoryRevIs {
        player: PlayerId,
        expected: InventoryRev,
    },
    ToolEpochIs {
        player: PlayerId,
        slot: SlotIndex,
        expected: u64,
    },
    ConnGenIs {
        player: PlayerId,
        expected: ConnGen,
    },
    EntityAlive {
        entity: EntityKey,
    },
    DropStackIs {
        entity: EntityKey,
        expected: ItemStack,
    },
    MiningSessionIs {
        player: PlayerId,
        expected_epoch: u64,
    },
    PlayerAbilitiesAre {
        player: PlayerId,
        mode: GameMode,
        allow_flight: bool,
    },
    PlayerCursorIs {
        player: PlayerId,
        expected: Option<ItemStack>,
    },
}

impl Precondition {
    pub(super) fn record(&self, footprint: &mut Footprint) {
        match self {
            Self::BlockStateIs { pos, .. }
            | Self::BlockEntityGenIs { pos, .. }
            | Self::BlockEntityFieldIs { pos, .. }
            | Self::ContainerRevIs { pos, .. }
            | Self::ContainerSlotIs { pos, .. } => footprint.record_block(*pos),
            Self::InventoryRevIs { player, .. }
            | Self::ToolEpochIs { player, .. }
            | Self::ConnGenIs { player, .. }
            | Self::MiningSessionIs { player, .. }
            | Self::PlayerAbilitiesAre { player, .. }
            | Self::PlayerCursorIs { player, .. } => footprint.record_player(*player),
            Self::EntityAlive { entity } | Self::DropStackIs { entity, .. } => {
                footprint.record_entity(entity.id)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum StateOp {
    SetBlock {
        pos: BlockPos,
        state: BlockStateId,
    },
    SetContainerSlot {
        pos: BlockPos,
        slot: usize,
        item: Option<ItemStack>,
    },
    SetBlockEntityField {
        pos: BlockPos,
        key: String,
        value: Option<TypedNbtValue>,
    },
    PlaceBlockEntity {
        pos: BlockPos,
        state: BlockStateId,
        kind: String,
        container_capacity: Option<usize>,
        nbt: TypedNbtCompound,
    },
    /// Change a registered BE block state without replacing its owner.
    UpdateBlockEntityState {
        pos: BlockPos,
        state: BlockStateId,
    },
    /// Remove the owner and replace its block in the same staged commit.
    RemoveBlockEntity {
        pos: BlockPos,
        new_state: BlockStateId,
    },
    SetPlayerSlot {
        player: PlayerId,
        slot: SlotIndex,
        item: Option<ItemStack>,
    },
    SelectPlayerHotbar {
        player: PlayerId,
        slot: u8,
    },
    SetPlayerCursor {
        player: PlayerId,
        item: Option<ItemStack>,
    },
    DamagePlayerHeldTool {
        player: PlayerId,
        delta: u32,
        max_damage: u32,
    },
    GivePlayerItem {
        player: PlayerId,
        item: ItemStack,
        max_stack: u16,
    },
    ClearPlayerInventory {
        player: PlayerId,
    },
    SpawnItemDrop {
        position: Vec3d,
        velocity: Vec3d,
        item: ItemStack,
        pickup_delay_ticks: u32,
        pickup_owner: Option<PlayerId>,
    },
    DespawnEntity {
        entity: EntityKey,
    },
    SetPlayerPosition {
        player: PlayerId,
        position: Vec3d,
        rotation: Rotation,
        on_ground: Option<bool>,
    },
    SetPlayerGameMode {
        player: PlayerId,
        mode: GameMode,
    },
    SetPlayerFlight {
        player: PlayerId,
        allow_flight: bool,
        flying: bool,
    },
    ApplyMobEffect {
        player: PlayerId,
        effect: MobEffectId,
        amplifier: u8,
        duration_ticks: u32,
    },
    RemoveMobEffect {
        player: PlayerId,
        effect: Option<MobEffectId>,
    },
    SetDropStack {
        entity: EntityKey,
        item: ItemStack,
        pickup_delay_ticks: Option<u16>,
        age_ticks: Option<i32>,
    },
    SetDropMotion {
        entity: EntityKey,
        position: Vec3d,
        velocity: Vec3d,
        on_ground: bool,
    },
    TickDropTimers {
        entity: EntityKey,
        age_ticks: i32,
        pickup_delay_ticks: u16,
    },
    BeginMining {
        player: PlayerId,
        target: BlockPos,
        expected_state: BlockStateId,
        start_tick: u64,
        held_slot: SlotIndex,
        tool_epoch: u64,
        progress: f32,
    },
    UpdateMiningProgress {
        player: PlayerId,
        progress: f32,
        delayed: bool,
    },
    ClearMining {
        player: PlayerId,
    },
}

impl StateOp {
    /// Check an actual requested write against the declared write footprint.
    /// Backends can use the same check before applying each staged operation.
    /// Newly allocated entity IDs and old drop chunks need live-owner checks.
    pub fn fits_footprint(&self, footprint: &Footprint) -> bool {
        match self {
            Self::SetBlock { pos, .. }
            | Self::SetContainerSlot { pos, .. }
            | Self::SetBlockEntityField { pos, .. }
            | Self::PlaceBlockEntity { pos, .. }
            | Self::UpdateBlockEntityState { pos, .. }
            | Self::RemoveBlockEntity { pos, .. } => {
                footprint.contains_block(*pos) && footprint.contains_chunk(pos.chunk_pos())
            }
            Self::SetPlayerSlot { player, .. }
            | Self::DamagePlayerHeldTool { player, .. }
            | Self::GivePlayerItem { player, .. }
            | Self::ClearPlayerInventory { player }
            | Self::SetPlayerPosition { player, .. }
            | Self::SetPlayerGameMode { player, .. }
            | Self::SetPlayerFlight { player, .. }
            | Self::ApplyMobEffect { player, .. }
            | Self::RemoveMobEffect { player, .. }
            | Self::SelectPlayerHotbar { player, .. }
            | Self::SetPlayerCursor { player, .. } => footprint.contains_player(*player),
            Self::SpawnItemDrop { position, .. } => {
                chunk_at(*position).is_ok_and(|chunk| footprint.contains_chunk(chunk))
            }
            Self::SetDropMotion {
                entity, position, ..
            } => {
                footprint.contains_entity(entity.id)
                    && chunk_at(*position).is_ok_and(|chunk| footprint.contains_chunk(chunk))
            }
            Self::DespawnEntity { entity }
            | Self::SetDropStack { entity, .. }
            | Self::TickDropTimers { entity, .. } => footprint.contains_entity(entity.id),
            Self::BeginMining { player, target, .. } => {
                footprint.contains_player(*player)
                    && footprint.contains_block(*target)
                    && footprint.contains_chunk(target.chunk_pos())
            }
            Self::UpdateMiningProgress { player, .. } | Self::ClearMining { player } => {
                footprint.contains_player(*player)
            }
        }
    }
    #[expect(
        clippy::too_many_lines,
        reason = "existing exhaustive operation path, split at the next owner change"
    )]
    pub(super) fn record(
        &self,
        footprint: &mut Footprint,
        work: &mut PostCommitWork,
        neighbor_sources: &mut BTreeSet<BlockPos>,
    ) -> Result<(), Reject> {
        match self {
            Self::SetBlock { pos, .. }
            | Self::UpdateBlockEntityState { pos, .. }
            | Self::RemoveBlockEntity { pos, .. } => {
                footprint.record_block(*pos);
                work.dirty_chunks.insert(pos.chunk_pos());
                // One queue job per changed source; the executor expands its neighbors.
                if neighbor_sources.insert(*pos) {
                    work.neighbor_updates.push(*pos);
                }
                work.packet_hints
                    .push(PublishHint::Resync(ResyncHint::Block(*pos)));
            }
            Self::SetContainerSlot { pos, item, .. } => {
                if item.as_ref().is_some_and(|stack| stack.count == 0) {
                    return Err(Reject::new(
                        RejectCode::InvalidInput,
                        "empty container stack must be None",
                        None,
                    ));
                }
                footprint.record_block(*pos);
                work.dirty_chunks.insert(pos.chunk_pos());
            }
            Self::SetBlockEntityField { pos, key, .. } => {
                if key.is_empty() || matches!(key.as_str(), "id" | "x" | "y" | "z" | "Items") {
                    return Err(Reject::new(
                        RejectCode::InvalidInput,
                        "empty or reserved block entity field key",
                        None,
                    ));
                }
                footprint.record_block(*pos);
                work.dirty_chunks.insert(pos.chunk_pos());
            }
            Self::PlaceBlockEntity {
                pos,
                kind,
                container_capacity,
                nbt,
                ..
            } => {
                if kind.is_empty() || container_capacity.is_some_and(|cap| !(1..=54).contains(&cap))
                {
                    return Err(Reject::new(
                        RejectCode::InvalidInput,
                        "invalid block entity kind or container capacity",
                        None,
                    ));
                }
                if ["id", "x", "y", "z", "Items"]
                    .into_iter()
                    .any(|key| nbt.get(key).is_some())
                {
                    return Err(Reject::new(
                        RejectCode::InvalidInput,
                        "reserved block entity placement NBT key",
                        None,
                    ));
                }
                footprint.record_block(*pos);
                work.dirty_chunks.insert(pos.chunk_pos());
                if neighbor_sources.insert(*pos) {
                    work.neighbor_updates.push(*pos);
                }
                work.packet_hints
                    .push(PublishHint::Resync(ResyncHint::Block(*pos)));
            }
            Self::SetPlayerSlot { player, .. }
            | Self::DamagePlayerHeldTool { player, .. }
            | Self::GivePlayerItem { player, .. }
            | Self::ClearPlayerInventory { player } => {
                footprint.record_player(*player);
                work.dirty_players.insert(*player);
                work.packet_hints
                    .push(PublishHint::Resync(ResyncHint::PlayerInventory(*player)));
            }
            Self::SelectPlayerHotbar { player, slot } => {
                if *slot >= 9 {
                    return Err(Reject::new(
                        RejectCode::InvalidInput,
                        "hotbar slot outside 0..9",
                        Some(ResyncHint::PlayerInventory(*player)),
                    ));
                }
                footprint.record_player(*player);
                work.dirty_players.insert(*player);
                work.packet_hints
                    .push(PublishHint::Resync(ResyncHint::PlayerInventory(*player)));
            }
            Self::SetPlayerCursor { player, item } => {
                if item.as_ref().is_some_and(|stack| stack.count == 0) {
                    return Err(Reject::new(
                        RejectCode::InvalidInput,
                        "empty carried stack must be None",
                        Some(ResyncHint::PlayerInventory(*player)),
                    ));
                }
                footprint.record_player(*player);
                work.dirty_players.insert(*player);
                work.packet_hints
                    .push(PublishHint::Resync(ResyncHint::PlayerInventory(*player)));
            }
            Self::SpawnItemDrop {
                position,
                velocity,
                item,
                pickup_delay_ticks,
                ..
            } => {
                let chunk = chunk_at(*position)?;
                let delay = u16::try_from(*pickup_delay_ticks).map_err(|_| invalid_drop_timer())?;
                check_pickup_delay(delay)?;
                if !velocity.is_finite() || item.count == 0 {
                    return Err(Reject::new(
                        RejectCode::InvalidInput,
                        "invalid drop velocity or empty stack",
                        None,
                    ));
                }
                footprint.record_chunk(chunk);
                work.dirty_chunks.insert(chunk);
                work.packet_hints.push(PublishHint::Chunk(chunk));
            }
            Self::DespawnEntity { entity } => {
                footprint.record_entity(entity.id);
                work.packet_hints.push(PublishHint::Entity(*entity));
                // Its owner resolves and marks the actual old chunk from the live entity.
            }
            Self::SetPlayerPosition {
                player,
                position,
                rotation,
                ..
            } => {
                if !position.is_finite() || !rotation.yaw.is_finite() || !rotation.pitch.is_finite()
                {
                    return Err(Reject::new(
                        RejectCode::InvalidInput,
                        "non-finite movement",
                        Some(ResyncHint::PlayerPosition(*player)),
                    ));
                }
                footprint.record_player(*player);
                work.dirty_players.insert(*player);
                work.packet_hints
                    .push(PublishHint::Resync(ResyncHint::PlayerPosition(*player)));
            }
            Self::SetPlayerGameMode { player, .. } | Self::SetPlayerFlight { player, .. } => {
                footprint.record_player(*player);
                work.dirty_players.insert(*player);
                work.packet_hints
                    .push(PublishHint::Resync(ResyncHint::PlayerAbilities(*player)));
            }
            Self::ApplyMobEffect { player, .. } | Self::RemoveMobEffect { player, .. } => {
                footprint.record_player(*player);
                work.dirty_players.insert(*player);
                // Effect packets are feature-provided publish hints, not ability packets.
            }
            Self::SetDropStack {
                entity,
                item,
                pickup_delay_ticks,
                age_ticks,
            } => {
                if item.count == 0 {
                    return Err(Reject::new(
                        RejectCode::InvalidInput,
                        "empty drop must be despawned",
                        None,
                    ));
                }
                if let Some(age) = age_ticks {
                    check_drop_age(*age)?;
                }
                if let Some(delay) = pickup_delay_ticks {
                    check_pickup_delay(*delay)?;
                }
                footprint.record_entity(entity.id);
                work.packet_hints.push(PublishHint::Entity(*entity));
            }
            Self::SetDropMotion {
                entity,
                position,
                velocity,
                ..
            } => {
                let chunk = chunk_at(*position)?;
                if !velocity.is_finite() {
                    return Err(Reject::new(
                        RejectCode::InvalidInput,
                        "nonfinite drop velocity",
                        None,
                    ));
                }
                footprint.record_entity(entity.id);
                footprint.record_chunk(chunk);
                work.packet_hints.push(PublishHint::Entity(*entity));
            }
            Self::TickDropTimers {
                entity,
                age_ticks,
                pickup_delay_ticks,
            } => {
                check_drop_age(*age_ticks)?;
                check_pickup_delay(*pickup_delay_ticks)?;
                footprint.record_entity(entity.id);
                // Timer-only mutations are not visible entity packets. The
                // real owner resolves the affected persisted chunk on commit.
            }
            Self::BeginMining {
                player,
                target,
                progress,
                ..
            } => {
                check_progress(*progress)?;
                footprint.record_player(*player);
                footprint.record_block(*target);
                // Mining session state is transient; no player save dirty mark.
            }
            Self::UpdateMiningProgress {
                player, progress, ..
            } => {
                check_progress(*progress)?;
                footprint.record_player(*player);
            }
            Self::ClearMining { player } => footprint.record_player(*player),
        }
        Ok(())
    }
}

fn invalid_drop_timer() -> Reject {
    Reject::new(
        RejectCode::InvalidInput,
        "invalid signed drop age or pickup delay",
        None,
    )
}

fn check_drop_age(age_ticks: i32) -> Result<(), Reject> {
    if age_ticks != -32768 && !(0..=6000).contains(&age_ticks) {
        return Err(invalid_drop_timer());
    }
    Ok(())
}

fn check_pickup_delay(pickup_delay_ticks: u16) -> Result<(), Reject> {
    if pickup_delay_ticks > 32767 {
        return Err(invalid_drop_timer());
    }
    Ok(())
}

fn check_progress(progress: f32) -> Result<(), Reject> {
    if !progress.is_finite() || progress < 0.0 {
        return Err(Reject::new(
            RejectCode::InvalidInput,
            "invalid mining progress",
            None,
        ));
    }
    Ok(())
}

fn chunk_at(position: Vec3d) -> Result<ChunkPos, Reject> {
    let x = position.x.floor();
    let z = position.z.floor();
    if !position.is_finite()
        || x < f64::from(i32::MIN)
        || x > f64::from(i32::MAX)
        || z < f64::from(i32::MIN)
        || z > f64::from(i32::MAX)
    {
        return Err(Reject::new(
            RejectCode::InvalidInput,
            "drop location outside coordinate range",
            None,
        ));
    }
    Ok(BlockPos {
        x: x as i32,
        y: 0,
        z: z as i32,
    }
    .chunk_pos())
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResyncHint {
    Block(BlockPos),
    PlayerInventory(PlayerId),
    PlayerPosition(PlayerId),
    PlayerAbilities(PlayerId),
    Batch(Vec<ResyncHint>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectCode {
    InvalidInput,
    Cancelled,
    StalePrecondition,
    ReservationFailed,
    IsolatedFootprint,
    InternalInvariant,
    BackendRejected,
    RuleViolation,
    PermissionDenied,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reject {
    pub code: RejectCode,
    pub message: String,
    pub resync: Option<ResyncHint>,
}

impl Reject {
    pub fn new(code: RejectCode, message: impl Into<String>, resync: Option<ResyncHint>) -> Self {
        Self {
            code,
            message: message.into(),
            resync,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreEventSpec {
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreEventDecision {
    Continue,
    Cancel,
    OverrideDrop(bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostEventSpec {
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PublishHint {
    Resync(ResyncHint),
    Entity(EntityKey),
    Chunk(ChunkPos),
}

/// Four independently reconciled channels: neighbors, dirty marks, current-state
/// packets and at-most-once post events. A dirty chunk and player are the same channel.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PostCommitWork {
    pub neighbor_updates: Vec<BlockPos>,
    pub dirty_chunks: BTreeSet<ChunkPos>,
    pub dirty_players: BTreeSet<PlayerId>,
    pub packet_hints: Vec<PublishHint>,
    pub post_events: Vec<PostEventSpec>,
}
