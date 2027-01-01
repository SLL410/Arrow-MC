use super::DropEntitySnapshot;
use crate::change::{
    MutationCause, PlannedTx, PlannedTxBuilder, Precondition, Reject, RejectCode, ResyncHint,
    StateOp,
};
use crate::item::{InventoryBox, InventoryRead};
use crate::types::{ConnGen, PlayerId};

/// The authoritative collision dispatch supplies the contacted drop and the
/// matching live player's connection generation and effective item limit.
#[derive(Clone, Copy, Debug)]
pub struct DropPickupInput<'a> {
    pub player: PlayerId,
    pub conn_gen: ConnGen,
    pub drop: &'a DropEntitySnapshot,
    pub max_stack: u16,
}

/// Plan a single atomic pickup, possibly with a nonempty remainder. The shared
/// inventory give planner provides exact slot mutations, so pickup cannot invent
/// inventory capacity or independently reproduce the slot insertion algorithm.
/// A valid pickup with zero capacity is unchanged (`Ok(None)`): no transaction,
/// mutation or inventory resync. Invalid snapshots and inconsistent plans reject.
pub fn plan_drop_pickup(
    input: DropPickupInput<'_>,
    inventory: &InventoryBox,
) -> Result<Option<PlannedTx>, Reject> {
    let drop = input.drop;
    let resync = ResyncHint::PlayerInventory(input.player);
    if drop.pickup_delay != 0 || drop.age >= 6000 {
        return Err(Reject::new(
            RejectCode::RuleViolation,
            "drop is not yet eligible for pickup or has expired",
            Some(resync),
        ));
    }
    if drop.stack.count == 0 || drop.stack.count > input.max_stack || !drop.position.is_finite() {
        return Err(Reject::new(
            RejectCode::InvalidInput,
            "invalid drop snapshot or effective stack limit",
            Some(resync),
        ));
    }
    let revision = inventory.revision();
    let (slot_changes, remainder) = inventory
        .plan_give_item(drop.stack.clone(), input.max_stack)
        .map_err(|error| {
            Reject::new(
                RejectCode::RuleViolation,
                format!("cannot plan pickup: {error:?}"),
                Some(resync.clone()),
            )
        })?;
    let remaining = remainder.as_ref().map_or(0, |stack| stack.count);
    if slot_changes.is_empty() && remainder.as_ref() == Some(&drop.stack) {
        return Ok(None);
    }
    if slot_changes.is_empty() || remaining >= drop.stack.count {
        return Err(Reject::new(
            RejectCode::RuleViolation,
            "inventory has no capacity for this drop",
            Some(resync),
        ));
    }
    if let Some(ref stack) = remainder
        && (stack.count == 0
            || stack.item != drop.stack.item
            || stack.components != drop.stack.components)
    {
        return Err(Reject::new(
            RejectCode::InvalidInput,
            "inventory planner returned an invalid remainder",
            Some(resync),
        ));
    }
    let mut tx = PlannedTxBuilder::new(MutationCause::Tick);
    tx.resync(resync)
        .require(Precondition::ConnGenIs {
            player: input.player,
            expected: input.conn_gen,
        })
        .require(Precondition::InventoryRevIs {
            player: input.player,
            expected: revision,
        })
        .require(Precondition::EntityAlive {
            entity: drop.entity,
        })
        .require(Precondition::DropStackIs {
            entity: drop.entity,
            expected: drop.stack.clone(),
        });
    for (slot, item) in slot_changes {
        tx.push(StateOp::SetPlayerSlot {
            player: input.player,
            slot,
            item: Some(item),
        })?;
    }
    match remainder {
        Some(item) => tx.push(StateOp::SetDropStack {
            entity: drop.entity,
            item,
            // Partial pickup does not reset the drop's age or delay.
            pickup_delay_ticks: None,
            age_ticks: None,
        })?,
        None => tx.push(StateOp::DespawnEntity {
            entity: drop.entity,
        })?,
    };
    Ok(Some(tx.build()))
}
