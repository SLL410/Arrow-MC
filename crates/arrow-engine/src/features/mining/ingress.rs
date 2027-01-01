//! Mining-owned protocol decoding. The feature only claims the three assigned
//! destroy actions; the enclosing hierarchical router retains all others.

use arrow_game::{
    change::{PlannedTx, Reject, RejectCode, ResyncHint, StateOp},
    item::InventoryRead,
    mining::{
        ClickedFace, DigCancelInput, DigFinishInput, DigStartInput, DigTickInput, MiningActor,
        MiningHarvestInput, MiningSpeedInput, MiningState, ToolTransformInput, advance_progress,
        plan_break, plan_cancel, plan_start_metered, plan_tool_transform,
    },
    types::{
        BlockPos, BlockRead, BlockStateId, ConnGen, CountingBlockRead, DeterministicRng, PlayerId,
        Vec3d,
    },
};

use super::adapter::MiningData;
use crate::{flow::FlowReadView, state::player::PlayerRecord};
use arrow_protocol::packets::play::{
    BlockFace, InteractionHand, PlayerAction, PlayerActionStatus, UseItemOn,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DigAction {
    Start,
    Abort,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DigPacket {
    pub action: DigAction,
    pub target: BlockPos,
    pub face: BlockFace,
    pub sequence: i32,
}

/// Other PlayerAction sub-actions are returned intact, never consumed as
/// successful mining actions.
pub fn decode_player_action(packet: PlayerAction) -> Result<DigPacket, PlayerAction> {
    let action = match packet.status {
        PlayerActionStatus::StartDestroyBlock => DigAction::Start,
        PlayerActionStatus::AbortDestroyBlock => DigAction::Abort,
        PlayerActionStatus::StopDestroyBlock => DigAction::Stop,
        PlayerActionStatus::ChangeDestroyDirection
        | PlayerActionStatus::DropAllItems
        | PlayerActionStatus::DropItem
        | PlayerActionStatus::ReleaseUseItem
        | PlayerActionStatus::SwapItemWithOffhand
        | PlayerActionStatus::Stab => return Err(packet),
    };
    Ok(DigPacket {
        action,
        target: game_pos(packet.location),
        face: packet.face,
        sequence: packet.sequence,
    })
}

/// A use-on-block candidate, not a promise that a tool transform exists.
/// Hand and hit evidence remain intact for live validation and routing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransformCandidate {
    pub hand: InteractionHand,
    pub target: BlockPos,
    pub face: BlockFace,
    pub cursor: [f32; 3],
    pub inside: bool,
    pub world_border_hit: bool,
    pub sequence: i32,
}

pub fn decode_use_item_on(packet: UseItemOn) -> TransformCandidate {
    TransformCandidate {
        hand: packet.hand,
        target: game_pos(packet.location),
        face: packet.face,
        cursor: [packet.cursor_x, packet.cursor_y, packet.cursor_z],
        inside: packet.inside,
        world_border_hit: packet.world_border_hit,
        sequence: packet.sequence,
    }
}

fn game_pos(pos: arrow_protocol::BlockPos) -> BlockPos {
    BlockPos {
        x: pos.x,
        y: pos.y,
        z: pos.z,
    }
}

/// Effective facts from the real world, attribute and permission owners,
/// for the current action target. Neither client hit flags nor a guessed
/// vanilla default are accepted as these facts. No Default implementation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MiningDigFacts {
    pub target: BlockPos,
    pub reach: f64,
    pub may_break: bool,
    pub mining_efficiency: f32,
    pub block_break_speed: f32,
    pub submerged_mining_speed: f32,
    pub eyes_underwater: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MiningTransformFacts {
    pub target: BlockPos,
    pub reach: f64,
    pub may_use: bool,
}

/// A short-lived read of actual owners. The caller must obtain fresh view,
/// target-specific facts and action RNG at ingress/tick time. No mutation,
/// session duplication, acknowledgement or plugin callback occurs here.
pub struct MiningPlanningRead<'a> {
    view: FlowReadView<'a>,
    data: &'a MiningData<'a>,
    player: PlayerId,
    conn_gen: ConnGen,
    tick: u64,
}

impl<'a> MiningPlanningRead<'a> {
    pub fn new(
        view: FlowReadView<'a>,
        data: &'a MiningData<'a>,
        player: PlayerId,
        conn_gen: ConnGen,
        tick: u64,
    ) -> Self {
        Self {
            view,
            data,
            player,
            conn_gen,
            tick,
        }
    }

    fn current_player(&self, target: BlockPos) -> Result<&PlayerRecord, Reject> {
        self.view
            .players
            .get(self.player)
            .filter(|record| record.conn_gen() == self.conn_gen)
            .ok_or_else(|| {
                reject(
                    target,
                    RejectCode::StalePrecondition,
                    "mining connection is no longer current",
                )
            })
    }

    fn actor(&self, record: &PlayerRecord, reach: f64) -> MiningActor {
        let inventory = record.inventory();
        let position = record.position();
        // Actual W1 standing-pose eye read; reach still comes from the live
        // effective-reach owner. Other poses are not asserted as supported.
        MiningActor {
            player: self.player,
            conn_gen: record.conn_gen(),
            inventory_rev: inventory.revision(),
            held_slot: inventory.held_slot(),
            tool_epoch: inventory.tool_swap_epoch(),
            game_mode: record.mode(),
            allow_flight: record.allow_flight(),
            eye: Vec3d::new(position.x, record.eye_y(), position.z),
            reach,
        }
    }

    fn state(&self, target: BlockPos) -> Result<BlockStateId, Reject> {
        self.view.world.block_state(target).ok_or_else(|| {
            reject(
                target,
                RejectCode::RuleViolation,
                "mining block is unavailable",
            )
        })
    }

    fn dig_inputs(
        &self,
        record: &PlayerRecord,
        state: BlockStateId,
        facts: MiningDigFacts,
    ) -> Result<(MiningSpeedInput, MiningHarvestInput), Reject> {
        let map_error = |error| {
            reject(
                facts.target,
                RejectCode::RuleViolation,
                format!("mining data: {error}"),
            )
        };
        let equipment = self
            .data
            .equipment(state, record.inventory().held_item())
            .map_err(map_error)?;
        let hardness = self.data.block_hardness(state).map_err(map_error)?;
        let (haste_amp, fatigue_amp) = self.data.speed_effects(record.effects());
        Ok((
            MiningSpeedInput {
                hardness,
                tool_speed: equipment.tool_speed,
                correct_for_drops: equipment.correct_for_drops,
                mining_efficiency: facts.mining_efficiency,
                haste_amp,
                fatigue_amp,
                block_break_speed: facts.block_break_speed,
                submerged_mining_speed: facts.submerged_mining_speed,
                eyes_underwater: facts.eyes_underwater,
                on_ground: record.on_ground(),
            },
            equipment.harvest,
        ))
    }

    fn check_break_scope(
        &self,
        plan: PlannedTx,
        state: BlockStateId,
        target: BlockPos,
        mut rng: DeterministicRng,
    ) -> Result<PlannedTx, Reject> {
        // W4 emits this pre-event only on a real break plan. Starting,
        // clearing, and progress-only plans do not spawn XP.
        if plan
            .pre_event()
            .is_some_and(|event| event.name == "BlockBreak")
        {
            self.data.require_non_xp_break(state).map_err(|error| {
                reject(
                    target,
                    RejectCode::RuleViolation,
                    format!("mining data: {error}"),
                )
            })?;
            // Domain-separated from the original block loot/tool stream.
            let contents_rng =
                DeterministicRng::from_seed(rng.next_u64() ^ u64::from_le_bytes(*b"BE_BREAK"));
            if let Some(disposition) = crate::features::container::container_break_disposition(
                self.view.world,
                self.data.official(),
                target,
                state,
                contents_rng,
            )
            .map_err(|error| reject(target, RejectCode::RuleViolation, error.to_string()))?
            {
                let index = plan.operations().iter().position(|op| matches!(op,
                    StateOp::SetBlock { pos, state } if *pos == target && *state == BlockStateId::AIR
                )).ok_or_else(|| reject(target, RejectCode::InvalidInput, "container break requires the original block write"))?;
                return plan.replace_required_operation(
                    index,
                    disposition.operations,
                    disposition.preconditions,
                );
            }
        }
        Ok(plan)
    }

    /// Abort uses the current session/actor, not block/loot/armor/XP or RNG.
    pub fn plan_abort(&self, packet: DigPacket, reach: f64) -> Result<PlannedTx, Reject> {
        if packet.action != DigAction::Abort {
            return Err(reject(
                packet.target,
                RejectCode::InvalidInput,
                "not an abort action",
            ));
        }
        let record = self.current_player(packet.target)?;
        let actor = self.actor(record, reach);
        plan_cancel(
            DigCancelInput {
                actor,
                target: packet.target,
            },
            record.mining_session(),
        )
    }

    /// Actual W4 planner with owner preimage/effective inputs; the caller
    /// retains the real sequence for eventual critical resync/ack.
    pub fn plan_dig(
        &self,
        packet: DigPacket,
        facts: MiningDigFacts,
        rng: DeterministicRng,
    ) -> Result<PlannedTx, Reject> {
        if packet.target != facts.target {
            return Err(reject(
                packet.target,
                RejectCode::StalePrecondition,
                "mining facts target differs",
            ));
        }
        if packet.action == DigAction::Abort {
            return self.plan_abort(packet, facts.reach);
        }
        let record = self.current_player(packet.target)?;
        let actor = self.actor(record, facts.reach);
        let session = record.mining_session();
        if packet.action == DigAction::Start {
            // R287/R305: share W4's production metered target read with the
            // W3 scaling workload. Resolve inputs only from its actual state.
            let mut reader = CountingBlockRead::new(self.view.world);
            let mut observed = None;
            let plan = plan_start_metered(
                &mut reader,
                packet.target,
                session,
                |state| {
                    let (speed, harvest) = self.dig_inputs(record, state, facts)?;
                    observed = Some(state);
                    Ok((
                        DigStartInput {
                            actor,
                            target: packet.target,
                            block_state: state,
                            block_is_air: self.data.is_air(state),
                            tick: self.tick,
                            speed,
                            may_break: facts.may_break,
                        },
                        harvest,
                    ))
                },
                self.data,
                rng.clone(),
            )?;
            let state = observed.ok_or_else(|| {
                reject(
                    packet.target,
                    RejectCode::InvalidInput,
                    "metered START completed without its target state",
                )
            })?;
            return self.check_break_scope(plan, state, packet.target, rng);
        }
        let state = self.state(packet.target)?;
        let (speed, harvest) = self.dig_inputs(record, state, facts)?;
        let plan = plan_break(
            DigFinishInput {
                actor,
                target: packet.target,
                block_state: state,
                block_is_air: self.data.is_air(state),
                tick: self.tick,
                speed,
                may_break: facts.may_break,
            },
            session,
            harvest,
            self.data,
            rng.clone(),
        )?;
        self.check_break_scope(plan, state, packet.target, rng)
    }

    /// Tick only an active owner session and its authoritative target.
    pub fn plan_tick(
        &self,
        facts: MiningDigFacts,
        rng: DeterministicRng,
    ) -> Result<Option<PlannedTx>, Reject> {
        let record = self.current_player(facts.target)?;
        let session = record.mining_session();
        let target = match session.state {
            MiningState::Mining { target, .. } | MiningState::DelayedDestroy { target, .. } => {
                target
            }
            MiningState::Idle | MiningState::AwaitingCommit { .. } => return Ok(None),
        };
        if target != facts.target {
            return Err(reject(
                target,
                RejectCode::StalePrecondition,
                "mining facts target differs",
            ));
        }
        let actor = self.actor(record, facts.reach);
        let state = self.state(target)?;
        let (speed, harvest) = self.dig_inputs(record, state, facts)?;
        let plan = advance_progress(
            DigTickInput {
                actor,
                target,
                block_state: state,
                block_is_air: self.data.is_air(state),
                tick: self.tick,
                speed,
                may_break: facts.may_break,
            },
            session,
            harvest,
            self.data,
            rng.clone(),
        )?;
        self.check_break_scope(plan, state, target, rng).map(Some)
    }

    /// Actual supported main-hand transforms only; None is not success/ack.
    /// Hit validity and permissions must come from the live owner.
    pub fn plan_transform(
        &self,
        packet: TransformCandidate,
        facts: MiningTransformFacts,
        rng: DeterministicRng,
    ) -> Result<Option<PlannedTx>, Reject> {
        if packet.hand != InteractionHand::MainHand {
            return Ok(None);
        }
        if packet.target != facts.target {
            return Err(reject(
                packet.target,
                RejectCode::StalePrecondition,
                "transform facts target differs",
            ));
        }
        let record = self.current_player(packet.target)?;
        let inventory = record.inventory();
        let Some(held) = inventory.held_item() else {
            return Ok(None);
        };
        let state = self.state(packet.target)?;
        if self.data.resolved_transform(held.item, state).is_none() {
            return Ok(None);
        }
        let equipment = self.data.equipment(state, Some(held)).map_err(|error| {
            reject(
                packet.target,
                RejectCode::RuleViolation,
                format!("mining data: {error}"),
            )
        })?;
        let actor = self.actor(record, facts.reach);
        plan_tool_transform(
            ToolTransformInput {
                actor,
                target: packet.target,
                block_state: state,
                face: clicked_face(packet.face),
                may_use: facts.may_use,
            },
            self.view.world,
            inventory,
            self.data,
            equipment.harvest.damage,
            equipment.harvest.enchantments,
            rng,
        )
        .map(Some)
    }
}

fn clicked_face(face: BlockFace) -> ClickedFace {
    match face {
        BlockFace::Down => ClickedFace::Down,
        BlockFace::Up => ClickedFace::Up,
        BlockFace::North => ClickedFace::North,
        BlockFace::South => ClickedFace::South,
        BlockFace::West => ClickedFace::West,
        BlockFace::East => ClickedFace::East,
    }
}

fn reject(target: BlockPos, code: RejectCode, message: impl Into<String>) -> Reject {
    Reject::new(code, message, Some(ResyncHint::Block(target)))
}
