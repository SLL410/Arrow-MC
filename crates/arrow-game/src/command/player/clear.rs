use crate::change::{MutationCause, PlannedTx, PlannedTxBuilder, Precondition, PublishHint, Reject, ResyncHint, StateOp};
use crate::command::spec::{connected_target, invalid, rule, CommandInput, CommandResolver, CommandSpec, GAMEMASTERS};
use crate::item::SlotIndex;

pub(super) const SPEC: CommandSpec = CommandSpec {
    name: "clear",
    aliases: &[],
    permission: GAMEMASTERS,
    usage: "/clear [target] [item]",
    execute,
};

fn execute(input: &CommandInput<'_>, resolver: &dyn CommandResolver) -> Result<PlannedTx, Reject> {
    if input.args.len() > 2 {
        return Err(invalid(SPEC.usage));
    }
    let (player, generation) = connected_target(input, resolver, input.args.first().copied())?;
    let inventory = resolver.inventory(player).ok_or_else(|| rule("Target inventory unavailable"))?;
    let item_filter = input.args.get(1).map(|name| resolver.resolve_item(name).map(|(id, _)| id).ok_or_else(|| invalid("Unknown item"))).transpose()?;
    let matched: Vec<_> = (0..41).map(SlotIndex).filter(|&slot| inventory.slot(slot).is_some_and(|stack| item_filter.is_none_or(|item| item == stack.item))).collect();
    if matched.is_empty() {
        return Err(rule("No matching items to clear"));
    }
    let mut plan = PlannedTxBuilder::new(MutationCause::Command);
    plan.require(Precondition::ConnGenIs { player, expected: generation });
    plan.require(Precondition::InventoryRevIs { player, expected: inventory.revision() });
    if item_filter.is_none() {
        plan.push(StateOp::ClearPlayerInventory { player })?;
    } else {
        for slot in matched {
            plan.push(StateOp::SetPlayerSlot { player, slot, item: None })?;
        }
    }
    plan.packet_hint(PublishHint::Resync(ResyncHint::PlayerInventory(player)));
    Ok(plan.build())
}
