use crate::change::{MutationCause, PlannedTx, PlannedTxBuilder, Precondition, PublishHint, Reject, ResyncHint, StateOp};
use crate::command::spec::{connected_target, invalid, rule, CommandInput, CommandResolver, CommandSpec, GAMEMASTERS};
use crate::types::GameMode;

pub(super) const SPEC: CommandSpec = CommandSpec {
    name: "gamemode",
    aliases: &[],
    permission: GAMEMASTERS,
    usage: "/gamemode <survival|creative|adventure|spectator> [target]",
    execute,
};

fn execute(input: &CommandInput<'_>, resolver: &dyn CommandResolver) -> Result<PlannedTx, Reject> {
    if !(1..=2).contains(&input.args.len()) {
        return Err(invalid(SPEC.usage));
    }
    let mode = match input.args[0] {
        "survival" => GameMode::Survival,
        "creative" => GameMode::Creative,
        "adventure" => GameMode::Adventure,
        "spectator" => GameMode::Spectator,
        _ => return Err(invalid("Unknown game mode")),
    };
    let (player, generation) = connected_target(input, resolver, input.args.get(1).copied())?;
    let allow_flight = matches!(mode, GameMode::Creative | GameMode::Spectator);
    let flying = match mode {
        GameMode::Spectator => true,
        GameMode::Creative => resolver.player_is_flying(player).ok_or_else(|| rule("Target flight state unavailable"))?,
        GameMode::Survival | GameMode::Adventure => false,
    };
    let mut plan = PlannedTxBuilder::new(MutationCause::Command);
    plan.require(Precondition::ConnGenIs { player, expected: generation });
    plan.push(StateOp::SetPlayerGameMode { player, mode })?;
    plan.push(StateOp::SetPlayerFlight { player, allow_flight, flying })?;
    plan.packet_hint(PublishHint::Resync(ResyncHint::PlayerAbilities(player)));
    Ok(plan.build())
}
