//! Read-only planning for per-tick player effect updates.

use arrow_game::{
    change::{MutationCause, PlannedTx, PlannedTxBuilder, Precondition, StateOp},
    effects::tick_effects,
};

use crate::state::player::PlayerStore;

/// The existing transaction builder's rejection type, without a new error layer.
pub use arrow_game::change::Reject as TxBuildError;

/// Build one generation-fenced tick transaction for each affected player.
/// The caller executes the plans through the normal flow/commit owner.
pub fn plan_player_effect_ticks(players: &PlayerStore) -> Result<Vec<PlannedTx>, TxBuildError> {
    let mut plans = Vec::new();
    for id in players.active_effect_players() {
        let Some(player) = players.get(id) else {
            continue;
        };
        let before = player.effects();
        if before.is_empty() {
            continue;
        }
        let mut now = before.to_vec();
        tick_effects(&mut now);

        let mut builder = PlannedTxBuilder::new(MutationCause::Tick);
        builder.require(Precondition::ConnGenIs {
            player: id,
            expected: player.conn_gen(),
        });
        for old in before {
            let op = match now.iter().find(|effect| effect.effect == old.effect) {
                Some(effect) => StateOp::ApplyMobEffect {
                    player: id,
                    effect: effect.effect,
                    amplifier: effect.amplifier,
                    duration_ticks: effect.remaining_ticks,
                },
                None => StateOp::RemoveMobEffect {
                    player: id,
                    effect: Some(old.effect),
                },
            };
            builder.push(op)?;
        }
        plans.push(builder.build());
    }
    Ok(plans)
}
