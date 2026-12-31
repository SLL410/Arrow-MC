use crate::change::{MutationCause, PlannedTx, PlannedTxBuilder, Precondition, PublishHint, Reject, ResyncHint, StateOp};
use crate::command::spec::{connected_target, invalid, rule, CommandInput, CommandResolver, CommandSpec, GAMEMASTERS};
use crate::item::{InventoryRead, ItemStack};

pub(super) const SPEC: CommandSpec = CommandSpec {
    name: "give",
    aliases: &[],
    permission: GAMEMASTERS,
    usage: "/give <target> <item> [count]",
    execute,
};

fn execute(input: &CommandInput<'_>, resolver: &dyn CommandResolver) -> Result<PlannedTx, Reject> {
    if !(2..=3).contains(&input.args.len()) {
        return Err(invalid(SPEC.usage));
    }
    let (player, generation) = connected_target(input, resolver, input.args.first().copied())?;
    let (item, max_stack) = resolver.resolve_item(input.args[1]).ok_or_else(|| invalid("Unknown item"))?;
    if max_stack == 0 {
        return Err(rule("Item stack limit unavailable"));
    }
    let count = input.args.get(2).map(|value| value.parse::<u16>().ok().filter(|count| *count > 0).ok_or_else(|| invalid("Give count must be positive"))).transpose()?.unwrap_or(1);
    // Official GiveCommand.giveItem caps the requested amount at 100 stacks.
    if u32::from(count) > u32::from(max_stack) * 100 {
        return Err(invalid("Give count exceeds 100 stacks"));
    }
    let inventory = resolver.inventory_box(player).ok_or_else(|| rule("Target inventory unavailable"))?;
    let (changes, remainder) = inventory.plan_give_item(ItemStack::new(item, count), max_stack).map_err(|error| rule(format!("Inventory give planning rejected: {error:?}")))?;
    let mut plan = PlannedTxBuilder::new(MutationCause::Command);
    plan.require(Precondition::ConnGenIs { player, expected: generation });
    plan.require(Precondition::InventoryRevIs { player, expected: inventory.revision() });
    plan.resync(ResyncHint::PlayerInventory(player));
    let mut placed = 0_u32;
    for (slot, replacement) in changes {
        let previous = inventory.slot(slot).map_or(0, |stack| stack.count);
        let added = replacement.count.checked_sub(previous).ok_or_else(|| rule("Give replacement decreases a slot"))?;
        if replacement.item != item || replacement.count > max_stack || added == 0 {
            return Err(rule("Invalid shared give replacement"));
        }
        placed += u32::from(added);
        plan.push(StateOp::SetPlayerSlot { player, slot, item: Some(replacement) })?;
    }
    let overflow = remainder.as_ref().map_or(0, |stack| stack.count);
    if placed + u32::from(overflow) != u32::from(count) {
        return Err(rule("Give plan does not conserve item count"));
    }
    if let Some(mut remainder) = remainder {
        if remainder.item != item {
            return Err(rule("Give remainder item differs from request"));
        }
        while remainder.count > 0 {
            let count = remainder.count.min(max_stack);
            let mut stack = remainder.clone();
            stack.count = count;
            remainder.count -= count;
            let drop = resolver.give_overflow_drop(player, &stack)?;
            if drop.item != stack || drop.pickup_delay_ticks != 0 {
                return Err(rule("Invalid give overflow drop"));
            }
            // Wave 1 preserves the actual overflow stack and zero pickup delay.
            // The official target UUID affinity is deferred to the approved Wave 2
            // optional pickup_owner field (R-077); never fabricate ownership here.
            plan.push(StateOp::SpawnItemDrop { position: drop.position, velocity: drop.velocity, item: stack, pickup_delay_ticks: 0 })?;
        }
    }
    plan.packet_hint(PublishHint::Resync(ResyncHint::PlayerInventory(player)));
    Ok(plan.build())
}
