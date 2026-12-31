use crate::change::{MutationCause, PlannedTx, PlannedTxBuilder, Precondition, Reject, StateOp};
use crate::command::spec::{connected_target, invalid, rule, CommandInput, CommandResolver, CommandSpec, GAMEMASTERS};

pub(super) const SPEC: CommandSpec = CommandSpec {
    name: "effect",
    aliases: &[],
    permission: GAMEMASTERS,
    usage: "/effect give <target> <effect> [seconds] [amplifier] | /effect clear <target> [effect]",
    execute,
};

fn execute(input: &CommandInput<'_>, resolver: &dyn CommandResolver) -> Result<PlannedTx, Reject> {
    let (player, generation, operation) = match input.args {
        ["give", name, effect, optional @ ..] if optional.len() <= 2 => {
            let (player, generation) = connected_target(input, resolver, Some(name))?;
            let effect = resolver.resolve_effect(effect).ok_or_else(|| invalid("Unknown effect"))?;
            let instant = resolver.effect_is_instant(effect).ok_or_else(|| rule("Effect metadata unavailable"))?;
            let seconds = optional.first().map(|value| {
                value.parse::<u32>().ok().filter(|value| (1..=1_000_000).contains(value)).ok_or_else(|| invalid("Effect seconds must be 1..1000000"))
            }).transpose()?;
            let amplifier = optional.get(1).map(|value| value.parse::<u8>().map_err(|_| invalid("Effect amplifier must be 0..255"))).transpose()?.unwrap_or(0);
            let duration_ticks = match (instant, seconds) {
                (true, Some(seconds)) => seconds,
                (true, None) => 1,
                (false, Some(seconds)) => seconds * 20,
                (false, None) => 600,
            };
            (player, generation, StateOp::ApplyMobEffect { player, effect, amplifier, duration_ticks })
        }
        ["clear", name, optional @ ..] if optional.len() <= 1 => {
            let (player, generation) = connected_target(input, resolver, Some(name))?;
            let effect = optional.first().map(|name| resolver.resolve_effect(name).ok_or_else(|| invalid("Unknown effect"))).transpose()?;
            (player, generation, StateOp::RemoveMobEffect { player, effect })
        }
        _ => return Err(invalid(SPEC.usage)),
    };
    let mut plan = PlannedTxBuilder::new(MutationCause::Command);
    plan.require(Precondition::ConnGenIs { player, expected: generation });
    plan.push(operation)?;
    Ok(plan.build())
}
