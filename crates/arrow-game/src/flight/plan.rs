use crate::change::{
    MutationCause, PlannedTx, PlannedTxBuilder, Precondition, Reject, RejectCode, ResyncHint,
    StateOp,
};
use crate::types::{ConnGen, GameMode, PlayerId, PlayerRead};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlightToggleInput {
    pub player: PlayerId,
    pub conn_gen: ConnGen,
    pub want_flying: bool,
}

pub fn plan_flight_toggle(
    input: FlightToggleInput,
    player_read: &impl PlayerRead,
) -> Result<PlannedTx, Reject> {
    let reject = |code, message| {
        Reject::new(
            code,
            message,
            Some(ResyncHint::PlayerAbilities(input.player)),
        )
    };
    if player_read.player_conn_gen(input.player) != Some(input.conn_gen) {
        return Err(reject(
            RejectCode::StalePrecondition,
            "stale player connection",
        ));
    }
    let mode = player_read.player_game_mode(input.player).ok_or_else(|| {
        reject(
            RejectCode::StalePrecondition,
            "player game mode unavailable",
        )
    })?;
    let allow_flight = player_read
        .player_allow_flight(input.player)
        .ok_or_else(|| {
            reject(
                RejectCode::StalePrecondition,
                "player flight permissions unavailable",
            )
        })?;
    let permitted = allow_flight || matches!(mode, GameMode::Creative | GameMode::Spectator);
    if input.want_flying && !permitted {
        return Err(reject(RejectCode::PermissionDenied, "player may not fly"));
    }

    let mut plan = PlannedTxBuilder::new(MutationCause::PlayerAction);
    plan.require(Precondition::ConnGenIs {
        player: input.player,
        expected: input.conn_gen,
    });
    plan.require(Precondition::PlayerAbilitiesAre {
        player: input.player,
        mode,
        allow_flight,
    });
    plan.resync(ResyncHint::PlayerAbilities(input.player));
    plan.push(StateOp::SetPlayerFlight {
        player: input.player,
        allow_flight,
        flying: input.want_flying,
    })?;
    Ok(plan.build())
}
