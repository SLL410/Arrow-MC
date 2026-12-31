use crate::change::{MutationCause, PlannedTx, PlannedTxBuilder, Precondition, PublishHint, Reject, ResyncHint, StateOp};
use crate::command::spec::{connected_target, coordinate, invalid, rule, CommandInput, CommandResolver, CommandSpec, GAMEMASTERS};
use crate::types::{Rotation, Vec3d};

pub(super) const SPEC: CommandSpec = CommandSpec {
    name: "tp",
    aliases: &["teleport"],
    permission: GAMEMASTERS,
    usage: "/tp [target] <x> <y> <z> [yaw pitch]",
    execute,
};

fn execute(input: &CommandInput<'_>, resolver: &dyn CommandResolver) -> Result<PlannedTx, Reject> {
    let (name, coords, angles) = match input.args.len() {
        3 => (None, &input.args[..3], &input.args[3..]),
        4 => (Some(input.args[0]), &input.args[1..4], &input.args[4..]),
        5 => (None, &input.args[..3], &input.args[3..]),
        6 => (Some(input.args[0]), &input.args[1..4], &input.args[4..]),
        _ => return Err(invalid(SPEC.usage)),
    };
    let (player, generation) = connected_target(input, resolver, name)?;
    let source_pos = input.issuer.and_then(|id| resolver.player_position(id));
    let x = coordinate(coords[0], source_pos.map(|p| p.x), true).ok_or_else(|| invalid("Invalid x coordinate"))?;
    let y = coordinate(coords[1], source_pos.map(|p| p.y), false).ok_or_else(|| invalid("Invalid y coordinate"))?;
    let z = coordinate(coords[2], source_pos.map(|p| p.z), true).ok_or_else(|| invalid("Invalid z coordinate"))?;
    if !(-30_000_000.0..30_000_000.0).contains(&x) || !(-30_000_000.0..30_000_000.0).contains(&z) || !(-20_000_000.0..20_000_000.0).contains(&y) {
        return Err(invalid("Teleport position outside world bounds"));
    }
    let rotation = if angles.is_empty() {
        resolver.player_rotation(player).ok_or_else(|| rule("Target rotation unavailable"))?
    } else {
        let source_rot = input.issuer.and_then(|id| resolver.player_rotation(id));
        let yaw = coordinate(angles[0], source_rot.map(|r| f64::from(r.yaw)), false).ok_or_else(|| invalid("Invalid yaw"))?;
        let pitch = coordinate(angles[1], source_rot.map(|r| f64::from(r.pitch)), false).ok_or_else(|| invalid("Invalid pitch"))?;
        Rotation { yaw: ((yaw + 180.0).rem_euclid(360.0) - 180.0) as f32, pitch: pitch.clamp(-90.0, 90.0) as f32 }
    };
    let mut plan = PlannedTxBuilder::new(MutationCause::Command);
    plan.require(Precondition::ConnGenIs { player, expected: generation });
    plan.push(StateOp::SetPlayerPosition { player, position: Vec3d { x, y, z }, rotation, on_ground: None })?;
    plan.packet_hint(PublishHint::Resync(ResyncHint::PlayerPosition(player)));
    Ok(plan.build())
}
