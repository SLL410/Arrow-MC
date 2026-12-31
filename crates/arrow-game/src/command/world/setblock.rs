use crate::change::{MutationCause, PlannedTx, PlannedTxBuilder, Precondition, PublishHint, Reject, ResyncHint, StateOp};
use crate::command::spec::{block_coordinate, invalid, rule, CommandInput, CommandResolver, CommandSpec, GAMEMASTERS};
use crate::types::BlockPos;

pub(super) const SPEC: CommandSpec = CommandSpec {
    name: "setblock",
    aliases: &[],
    permission: GAMEMASTERS,
    usage: "/setblock <x> <y> <z> <block> [replace|keep|destroy]",
    execute,
};

enum Mode { Replace, Keep, Destroy }

fn execute(input: &CommandInput<'_>, resolver: &dyn CommandResolver) -> Result<PlannedTx, Reject> {
    if !(4..=5).contains(&input.args.len()) {
        return Err(invalid(SPEC.usage));
    }
    let origin = input.issuer.and_then(|id| resolver.player_position(id));
    let pos = BlockPos {
        x: block_coordinate(input.args[0], origin.map(|p| p.x)).ok_or_else(|| invalid("Invalid x block coordinate"))?,
        y: block_coordinate(input.args[1], origin.map(|p| p.y)).ok_or_else(|| invalid("Invalid y block coordinate"))?,
        z: block_coordinate(input.args[2], origin.map(|p| p.z)).ok_or_else(|| invalid("Invalid z block coordinate"))?,
    };
    if !(-64..320).contains(&pos.y) || !(-30_000_000..30_000_000).contains(&pos.x) || !(-30_000_000..30_000_000).contains(&pos.z) {
        return Err(invalid("Block position outside world bounds"));
    }
    let state = resolver.resolve_block(input.args[3]).ok_or_else(|| invalid("Unknown block state"))?;
    let old = resolver.block_state(pos).ok_or_else(|| rule("Block position unavailable"))?;
    let mode = match input.args.get(4).copied().unwrap_or("replace") {
        "replace" => Mode::Replace,
        "keep" => Mode::Keep,
        "destroy" => Mode::Destroy,
        _ => return Err(invalid("Unknown setblock mode")),
    };
    let is_air = resolver.is_air(old).ok_or_else(|| rule("Existing block classification unavailable"))?;
    if matches!(mode, Mode::Keep) && !is_air {
        return Err(rule("Setblock keep requires an air block"));
    }
    if old == state && (!matches!(mode, Mode::Destroy) || is_air) {
        return Err(rule("Block is already in the requested state"));
    }
    let mut plan = PlannedTxBuilder::new(MutationCause::Command);
    plan.require(Precondition::BlockStateIs { pos, expected: old });
    plan.resync(ResyncHint::Block(pos));
    plan.push(StateOp::SetBlock { pos, state })?;
    if matches!(mode, Mode::Destroy) && !is_air {
        for drop in resolver.destroyed_block_drops(pos, old)? {
            plan.push(StateOp::SpawnItemDrop { position: drop.position, velocity: drop.velocity, item: drop.item, pickup_delay_ticks: drop.pickup_delay_ticks, pickup_owner: None })?;
        }
    }
    plan.packet_hint(PublishHint::Resync(ResyncHint::Block(pos)));
    Ok(plan.build())
}
