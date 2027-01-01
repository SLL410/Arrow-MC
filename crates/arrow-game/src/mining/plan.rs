use super::{
    DigCancelInput, DigFinishInput, DigStartInput, DigTickInput, LootRead, MiningActor,
    MiningHarvestInput, MiningSession, MiningSpeedInput, MiningState, apply_unbreaking,
    evaluate_mining_loot, mining_durability_cost, progress_at_tick, should_drop, within_reach,
};
use crate::change::{
    MutationCause, PlannedTx, PlannedTxBuilder, PostEventSpec, PreEventSpec, Precondition,
    PublishHint, Reject, RejectCode, ResyncHint, StateOp,
};
use crate::item::SlotIndex;
use crate::types::block_drop_velocity;
use crate::types::{
    BlockPos, BlockRead, BlockStateId, CountingBlockRead, DeterministicRng, GameMode, Vec3d,
};

fn reject(target: BlockPos, code: RejectCode, message: &str) -> Reject {
    Reject::new(code, message, Some(ResyncHint::Block(target)))
}

fn may_mine(actor: MiningActor, target: BlockPos, is_air: bool, permission: bool) -> bool {
    permission
        && !is_air
        && actor.game_mode != GameMode::Spectator
        && actor.held_slot.0 < 9
        && within_reach(actor, target)
}

fn builder(
    cause: MutationCause,
    actor: MiningActor,
    target: BlockPos,
    session: MiningSession,
) -> PlannedTxBuilder {
    let mut builder = PlannedTxBuilder::new(cause);
    builder
        .require(Precondition::ConnGenIs {
            player: actor.player,
            expected: actor.conn_gen,
        })
        .require(Precondition::MiningSessionIs {
            player: actor.player,
            expected_epoch: session.epoch,
        })
        .resync(ResyncHint::Block(target));
    builder
}

fn fence_mining(
    builder: &mut PlannedTxBuilder,
    actor: MiningActor,
    target: BlockPos,
    state: BlockStateId,
) {
    builder
        .require(Precondition::PlayerAbilitiesAre {
            player: actor.player,
            mode: actor.game_mode,
            allow_flight: actor.allow_flight,
        })
        .require(Precondition::InventoryRevIs {
            player: actor.player,
            expected: actor.inventory_rev,
        })
        .require(Precondition::ToolEpochIs {
            player: actor.player,
            slot: actor.held_slot,
            expected: actor.tool_epoch,
        })
        .require(Precondition::BlockStateIs {
            pos: target,
            expected: state,
        });
}

#[derive(Clone, Copy)]
struct ActiveMining {
    target: BlockPos,
    expected_state: BlockStateId,
    start_tick: u64,
    held_slot: SlotIndex,
    tool_epoch: u64,
    delayed: bool,
}

impl ActiveMining {
    fn from_state(state: MiningState) -> Option<Self> {
        match state {
            MiningState::Idle | MiningState::AwaitingCommit { .. } => None,
            MiningState::Mining {
                target,
                expected_state,
                start_tick,
                held_slot,
                tool_epoch,
                ..
            } => Some(Self {
                target,
                expected_state,
                start_tick,
                held_slot: SlotIndex(held_slot),
                tool_epoch,
                delayed: false,
            }),
            MiningState::DelayedDestroy {
                target,
                expected_state,
                start_tick,
                held_slot,
                tool_epoch,
                ..
            } => Some(Self {
                target,
                expected_state,
                start_tick,
                held_slot,
                tool_epoch,
                delayed: true,
            }),
        }
    }

    fn matches(self, actor: MiningActor, target: BlockPos, block_state: BlockStateId) -> bool {
        self.target == target
            && self.expected_state == block_state
            && self.held_slot == actor.held_slot
            && self.tool_epoch == actor.tool_epoch
    }
}

fn clear_session(
    cause: MutationCause,
    actor: MiningActor,
    target: BlockPos,
    session: MiningSession,
) -> Result<PlannedTx, Reject> {
    let mut builder = builder(cause, actor, target, session);
    builder.push(StateOp::ClearMining {
        player: actor.player,
    })?;
    builder.packet_hint(PublishHint::Resync(ResyncHint::Block(target)));
    Ok(builder.build())
}

/// Resolve the actual target through the metered world reader and then use
/// the normal START planner. The resolver supplies official block/tool facts
/// and the actor observation for the state returned by that lookup.
pub fn plan_start_metered<B: BlockRead + ?Sized>(
    reader: &mut CountingBlockRead<'_, B>,
    target: BlockPos,
    session: MiningSession,
    resolve: impl FnOnce(BlockStateId) -> Result<(DigStartInput, MiningHarvestInput), Reject>,
    loot: &(impl LootRead + ?Sized),
    rng: DeterministicRng,
) -> Result<PlannedTx, Reject> {
    let state = reader.block_state(target).ok_or_else(|| {
        reject(
            target,
            RejectCode::RuleViolation,
            "mining target unavailable",
        )
    })?;
    let (input, harvest) = resolve(state)?;
    if input.target != target || input.block_state != state {
        return Err(reject(
            target,
            RejectCode::InvalidInput,
            "resolved mining target or state differs from lookup",
        ));
    }
    plan_start(input, session, harvest, loot, rng)
}

/// START either makes one real break plan (creative or instant survival), or
/// captures the tool and block in the authoritative player's mining session.
pub fn plan_start(
    input: DigStartInput,
    session: MiningSession,
    harvest: MiningHarvestInput,
    loot: &(impl LootRead + ?Sized),
    rng: DeterministicRng,
) -> Result<PlannedTx, Reject> {
    let actor = input.actor;
    if !may_mine(actor, input.target, input.block_is_air, input.may_break) {
        return Err(reject(
            input.target,
            RejectCode::PermissionDenied,
            "mining is not permitted",
        ));
    }
    if actor.game_mode == GameMode::Creative {
        return finish_break(
            BreakContext {
                target: input.target,
                state: input.block_state,
                speed: input.speed,
                actor,
                session,
                cause: MutationCause::PlayerAction,
            },
            harvest,
            loot,
            rng,
        );
    }
    if input.speed.hardness < 0.0 {
        return Err(reject(
            input.target,
            RejectCode::RuleViolation,
            "unbreakable block",
        ));
    }
    let progress = progress_at_tick(input.speed, input.tick, input.tick).ok_or_else(|| {
        reject(
            input.target,
            RejectCode::InvalidInput,
            "invalid mining speed",
        )
    })?;
    if progress >= 1.0 {
        return finish_break(
            BreakContext {
                target: input.target,
                state: input.block_state,
                speed: input.speed,
                actor,
                session,
                cause: MutationCause::PlayerAction,
            },
            harvest,
            loot,
            rng,
        );
    }
    let mut builder = builder(MutationCause::PlayerAction, actor, input.target, session);
    fence_mining(&mut builder, actor, input.target, input.block_state);
    if let Some(previous) = session
        .state
        .target()
        .filter(|previous| *previous != input.target)
    {
        builder.packet_hint(PublishHint::Resync(ResyncHint::Block(previous)));
    }
    builder.push(StateOp::BeginMining {
        player: actor.player,
        target: input.target,
        expected_state: input.block_state,
        start_tick: input.tick,
        held_slot: actor.held_slot,
        tool_epoch: actor.tool_epoch,
        progress,
    })?;
    Ok(builder.build())
}

/// Ticks recompute progress from the current environment. A changed held-tool
/// epoch or block clears the actual session; movement and rotation alone do
/// not. Only an already-delayed session automatically destroys at >= 1.
pub fn advance_progress(
    input: DigTickInput,
    session: MiningSession,
    harvest: MiningHarvestInput,
    loot: &(impl LootRead + ?Sized),
    rng: DeterministicRng,
) -> Result<PlannedTx, Reject> {
    let actor = input.actor;
    let active = ActiveMining::from_state(session.state).ok_or_else(|| {
        reject(
            input.target,
            RejectCode::RuleViolation,
            "no active mining session",
        )
    })?;
    if !active.matches(actor, input.target, input.block_state)
        || !may_mine(actor, active.target, input.block_is_air, input.may_break)
        || input.speed.hardness < 0.0
        || actor.game_mode == GameMode::Creative
    {
        return clear_session(MutationCause::Tick, actor, active.target, session);
    }
    let progress =
        progress_at_tick(input.speed, active.start_tick, input.tick).ok_or_else(|| {
            reject(
                active.target,
                RejectCode::InvalidInput,
                "invalid mining tick/speed",
            )
        })?;
    if active.delayed && progress >= 1.0 {
        return finish_break(
            BreakContext {
                target: active.target,
                state: input.block_state,
                speed: input.speed,
                actor,
                session,
                cause: MutationCause::Tick,
            },
            harvest,
            loot,
            rng,
        );
    }
    let mut builder = builder(MutationCause::Tick, actor, active.target, session);
    fence_mining(&mut builder, actor, active.target, input.block_state);
    builder.push(StateOp::UpdateMiningProgress {
        player: actor.player,
        progress,
        delayed: active.delayed,
    })?;
    Ok(builder.build())
}

/// ABORT never creates a loot or durability operation.
pub fn plan_cancel(input: DigCancelInput, session: MiningSession) -> Result<PlannedTx, Reject> {
    let target = session.state.target().ok_or_else(|| {
        reject(
            input.target,
            RejectCode::RuleViolation,
            "no mining session to cancel",
        )
    })?;
    if target != input.target {
        return Err(reject(
            input.target,
            RejectCode::StalePrecondition,
            "cancel target differs from mining session",
        ));
    }
    clear_session(MutationCause::PlayerAction, input.actor, target, session)
}

/// STOP uses the official 0.7 threshold; an earlier finish enters the explicit
/// delayed lifecycle, retaining the original block, held tool and start tick.
pub fn plan_break(
    input: DigFinishInput,
    session: MiningSession,
    harvest: MiningHarvestInput,
    loot: &(impl LootRead + ?Sized),
    rng: DeterministicRng,
) -> Result<PlannedTx, Reject> {
    let actor = input.actor;
    let active = ActiveMining::from_state(session.state).ok_or_else(|| {
        reject(
            input.target,
            RejectCode::RuleViolation,
            "no active mining session",
        )
    })?;
    if !active.matches(actor, input.target, input.block_state)
        || !may_mine(actor, active.target, input.block_is_air, input.may_break)
        || input.speed.hardness < 0.0
        || actor.game_mode == GameMode::Creative
    {
        return clear_session(MutationCause::PlayerAction, actor, active.target, session);
    }
    let progress =
        progress_at_tick(input.speed, active.start_tick, input.tick).ok_or_else(|| {
            reject(
                active.target,
                RejectCode::InvalidInput,
                "invalid mining finish tick/speed",
            )
        })?;
    let threshold = if active.delayed { 1.0 } else { 0.7 };
    if progress >= threshold {
        return finish_break(
            BreakContext {
                target: active.target,
                state: input.block_state,
                speed: input.speed,
                actor,
                session,
                cause: MutationCause::PlayerAction,
            },
            harvest,
            loot,
            rng,
        );
    }
    let mut builder = builder(MutationCause::PlayerAction, actor, active.target, session);
    fence_mining(&mut builder, actor, active.target, input.block_state);
    builder.push(StateOp::UpdateMiningProgress {
        player: actor.player,
        progress,
        delayed: true,
    })?;
    Ok(builder.build())
}

/// Pinned 26.3 Block.popResource offsets the block center by three independent
/// random values in [-0.25,0.25), then lowers Y by half the item height.
/// EntityTypes ITEM builder sized(0.25,0.25) at offsets 3335-3341.
pub fn block_drop_position(target: BlockPos, rng: &mut DeterministicRng) -> Vec3d {
    let mut offset = || ((rng.next_u64() >> 11) as f64) * (0.5 / 9_007_199_254_740_992.0) - 0.25;
    Vec3d {
        x: f64::from(target.x) + 0.5 + offset(),
        y: f64::from(target.y) + 0.5 + offset() - 0.125,
        z: f64::from(target.z) + 0.5 + offset(),
    }
}

struct BreakContext {
    target: BlockPos,
    state: BlockStateId,
    speed: MiningSpeedInput,
    actor: MiningActor,
    session: MiningSession,
    cause: MutationCause,
}

fn finish_break(
    context: BreakContext,
    harvest: MiningHarvestInput,
    loot: &(impl LootRead + ?Sized),
    mut rng: DeterministicRng,
) -> Result<PlannedTx, Reject> {
    let BreakContext {
        target,
        state,
        speed,
        actor,
        session,
        cause,
    } = context;
    if harvest.enchantments.unbreaking > 255 || harvest.enchantments.fortune > 255 {
        return Err(reject(
            target,
            RejectCode::InvalidInput,
            "invalid mining enchantment level",
        ));
    }
    let mut builder = builder(cause, actor, target, session);
    fence_mining(&mut builder, actor, target, state);
    builder
        .pre_event(PreEventSpec {
            name: "BlockBreak".into(),
        })
        .post_event(PostEventSpec {
            name: "BlockBreak".into(),
        })
        .packet_hint(PublishHint::Resync(ResyncHint::Block(target)));
    builder.push(StateOp::SetBlock {
        pos: target,
        state: BlockStateId::AIR,
    })?;
    builder.push(StateOp::ClearMining {
        player: actor.player,
    })?;

    let damage =
        mining_durability_cost(actor.game_mode, speed.hardness, harvest.damage).and_then(|cost| {
            apply_unbreaking(
                cost,
                harvest.enchantments.unbreaking,
                harvest.held_item_is_armor,
                &mut rng,
            )
        });
    if let Some(cost) = damage {
        builder.push(StateOp::DamagePlayerHeldTool {
            player: actor.player,
            delta: cost.delta,
            max_damage: cost.max_damage,
        })?;
        builder.packet_hint(PublishHint::Resync(ResyncHint::PlayerInventory(
            actor.player,
        )));
    }
    if should_drop(actor.game_mode, speed.correct_for_drops) {
        let drops =
            evaluate_mining_loot(loot, state, harvest.enchantments, &mut rng).map_err(|error| {
                Reject::new(
                    RejectCode::RuleViolation,
                    format!("official mining loot: {error:?}"),
                    Some(ResyncHint::Block(target)),
                )
            })?;
        for item in drops {
            let position = block_drop_position(target, &mut rng);
            let velocity = block_drop_velocity(&mut rng);
            builder.push_drop(StateOp::SpawnItemDrop {
                position,
                velocity,
                item,
                pickup_delay_ticks: 10,
                pickup_owner: None,
            })?;
        }
    }
    Ok(builder.build())
}
