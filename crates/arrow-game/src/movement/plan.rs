use crate::change::{
    MutationCause, PlannedTx, PlannedTxBuilder, Precondition, Reject, RejectCode, ResyncHint,
    StateOp,
};
use crate::types::{ConnGen, PlayerId, PlayerRead, Rotation, Vec3d};

// MC 26.3 ServerGamePacketListenerImpl::clampHorizontal / clampVertical.
const HORIZONTAL_LIMIT: f64 = 30_000_000.0;
const VERTICAL_LIMIT: f64 = 20_000_000.0;

/// Base squared movement sanity threshold, not a complete physics check.
pub const WALKING_MAX_STEP_SQUARED: f64 = 100.0;
pub const FALL_FLYING_MAX_STEP_SQUARED: f64 = 300.0;

/// The owner supplies the actual movement context and limit. Ability flight
/// is not elytra fall-flying. A missing player/limit is not a default permit.
pub trait MovementRead: PlayerRead {
    fn max_single_step_squared(&self, player: PlayerId) -> Option<f64>;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MoveInput {
    pub player: PlayerId,
    pub conn_gen: ConnGen,
    pub target_pos: Vec3d,
    pub target_rot: Rotation,
    pub on_ground: bool,
}

// MC 26.3 Mth.wrapDegrees(float) uses signed remainder, then adjusts
// the two endpoints. Avoid adding 180 before remainder (which rounds
// ordinary small angles and can erase the sign of zero).
fn wrap_degrees(angle: f32) -> f32 {
    if (-180.0..180.0).contains(&angle) {
        return angle;
    }
    let wrapped = angle % 360.0;
    if wrapped >= 180.0 {
        wrapped - 360.0
    } else if wrapped < -180.0 {
        wrapped + 360.0
    } else {
        wrapped
    }
}

pub fn plan_move(input: MoveInput, player_read: &impl MovementRead) -> Result<PlannedTx, Reject> {
    let reject = |code, message| {
        Reject::new(
            code,
            message,
            Some(ResyncHint::PlayerPosition(input.player)),
        )
    };
    if player_read.player_conn_gen(input.player) != Some(input.conn_gen) {
        return Err(reject(
            RejectCode::StalePrecondition,
            "stale player connection",
        ));
    }
    if !input.target_pos.is_finite()
        || !input.target_rot.yaw.is_finite()
        || !input.target_rot.pitch.is_finite()
    {
        return Err(reject(RejectCode::InvalidInput, "non-finite movement"));
    }
    if input.target_pos.x.abs() > HORIZONTAL_LIMIT
        || input.target_pos.z.abs() > HORIZONTAL_LIMIT
        || input.target_pos.y.abs() > VERTICAL_LIMIT
    {
        return Err(reject(
            RejectCode::InvalidInput,
            "movement outside player coordinate bounds",
        ));
    }
    let current = player_read
        .player_position(input.player)
        .ok_or_else(|| reject(RejectCode::StalePrecondition, "player position unavailable"))?;
    let limit = player_read
        .max_single_step_squared(input.player)
        .ok_or_else(|| {
            reject(
                RejectCode::StalePrecondition,
                "movement threshold unavailable",
            )
        })?;
    let step_squared = input.target_pos.distance_sq(current);
    if !current.is_finite() || !limit.is_finite() || limit < 0.0 || !step_squared.is_finite() {
        return Err(reject(
            RejectCode::InvalidInput,
            "invalid authoritative movement context",
        ));
    }
    if step_squared > limit {
        return Err(reject(
            RejectCode::RuleViolation,
            "movement exceeds the step threshold",
        ));
    }

    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    plan.require(Precondition::ConnGenIs {
        player: input.player,
        expected: input.conn_gen,
    });
    plan.resync(ResyncHint::PlayerPosition(input.player));
    plan.push(StateOp::SetPlayerPosition {
        player: input.player,
        position: input.target_pos,
        rotation: Rotation {
            yaw: wrap_degrees(input.target_rot.yaw),
            pitch: wrap_degrees(input.target_rot.pitch).clamp(-90.0, 90.0),
        },
        on_ground: Some(input.on_ground),
    })?;
    Ok(plan.build())
}
