//! One-item deterministic push/pull proposals. The engine supplies actual
//! neighboring containers, enabled state and the post-decrement cooldown.
use super::{
    ChestView, ContainerPlanError, ContainerTarget, ContainerTransferPlan, ContainerView,
    FURNACE_CAPACITY, FURNACE_FUEL, FURNACE_INPUT, FURNACE_OUTPUT, FurnaceRuleResolver,
    can_place_furnace_item, merge_slot, remaining, stack_limit,
};

pub const HOPPER_CAPACITY: usize = 5;
/// Pinned MC 26.3 HopperBlockEntity.tryMoveItems sets 8 after a successful move.
/// The owner commits/schedules cooldown with the actual successful operation.
pub const HOPPER_TRANSFER_COOLDOWN_TICKS: u32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HopperFace {
    Top,
    Side,
    Bottom,
}

#[derive(Clone, Copy)]
pub enum HopperEndpoint<'a> {
    Chest(ChestView<'a>),
    Hopper(ContainerView<'a>),
    Furnace {
        view: ContainerView<'a>,
        face: HopperFace,
    },
}

fn validate_hopper(hopper: ContainerView<'_>) -> Result<(), ContainerPlanError> {
    if !matches!(hopper.target, ContainerTarget::Container(_)) {
        return Err(ContainerPlanError::InvalidTarget);
    }
    hopper.require_capacity(HOPPER_CAPACITY)
}

impl<'a> HopperEndpoint<'a> {
    fn fence(self, plan: &mut ContainerTransferPlan) -> Result<(), ContainerPlanError> {
        match self {
            Self::Chest(chest) => chest.fence(plan),
            Self::Hopper(view) => {
                validate_hopper(view)?;
                plan.expect(view)
            }
            Self::Furnace { view, .. } => {
                if !matches!(view.target, ContainerTarget::Container(_)) {
                    return Err(ContainerPlanError::InvalidTarget);
                }
                view.require_capacity(FURNACE_CAPACITY)?;
                plan.expect(view)
            }
        }
    }

    fn ordered_slots(
        self,
        inserting: bool,
    ) -> Result<Vec<(ContainerView<'a>, usize)>, ContainerPlanError> {
        match self {
            Self::Chest(chest) => (0..chest.capacity())
                .map(|index| chest.locate(index))
                .collect(),
            Self::Hopper(view) => Ok((0..HOPPER_CAPACITY).map(|index| (view, index)).collect()),
            Self::Furnace { view, face } => {
                // D-030 scoped faces: top inputs, side fuels, bottom extracts
                // output. The additional vanilla fuel-bucket bottom extraction
                // is intentionally outside this contract, not simulated.
                let slot = match (inserting, face) {
                    (true, HopperFace::Top) => Some(FURNACE_INPUT),
                    (true, HopperFace::Side) => Some(FURNACE_FUEL),
                    (false, HopperFace::Bottom) => Some(FURNACE_OUTPUT),
                    _ => None,
                };
                Ok(slot.into_iter().map(|index| (view, index)).collect())
            }
        }
    }

    fn accepts(
        self,
        slot: usize,
        item: &crate::item::ItemStack,
        rules: &(impl FurnaceRuleResolver + ?Sized),
    ) -> Result<bool, ContainerPlanError> {
        match self {
            Self::Furnace { .. } => can_place_furnace_item(slot, item, rules),
            _ => Ok(true),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HopperTransferPlan {
    pub transfer: ContainerTransferPlan,
    /// Projected cooldown; unchanged for a valid no-op, 8 only if the
    /// accompanying one-item transfer is applied atomically.
    pub new_cooldown_ticks: u32,
}

fn plan_hopper_transfer(
    hopper: ContainerView<'_>,
    other: HopperEndpoint<'_>,
    pushing: bool,
    enabled: bool,
    cooldown_ticks: u32,
    rules: &(impl FurnaceRuleResolver + ?Sized),
) -> Result<HopperTransferPlan, ContainerPlanError> {
    validate_hopper(hopper)?;
    let mut plan = ContainerTransferPlan::default();
    other.fence(&mut plan)?;
    if plan
        .expected_revisions
        .iter()
        .any(|(target, _)| *target == hopper.target)
    {
        return Err(ContainerPlanError::InvalidPair);
    }
    plan.expect(hopper)?;
    if !enabled || cooldown_ticks != 0 {
        return Ok(HopperTransferPlan {
            transfer: plan,
            new_cooldown_ticks: cooldown_ticks,
        });
    }
    let hopper_endpoint = HopperEndpoint::Hopper(hopper);
    let (source, dest) = if pushing {
        (hopper_endpoint, other)
    } else {
        (other, hopper_endpoint)
    };
    let destinations = dest.ordered_slots(true)?;
    for (src, from) in source.ordered_slots(false)? {
        let Some(stack) = src.read(from)? else {
            continue;
        };
        let max = stack_limit(rules, stack)?;
        for empty_pass in [false, true] {
            for &(dst, to) in &destinations {
                let old = dst.read(to)?;
                if old.is_none() != empty_pass || !dest.accepts(to, stack, rules)? {
                    continue;
                }
                if let Some((moved, updated)) = merge_slot(old, stack, 1, max)? {
                    plan.write(dst, to, Some(updated))?;
                    plan.write(src, from, remaining(stack, moved)?)?;
                    return Ok(HopperTransferPlan {
                        transfer: plan,
                        new_cooldown_ticks: HOPPER_TRANSFER_COOLDOWN_TICKS,
                    });
                }
            }
        }
    }
    Ok(HopperTransferPlan {
        transfer: plan,
        new_cooldown_ticks: cooldown_ticks,
    })
}

/// Move one item from the first eligible hopper slot to the supplied output
/// target. Full, disabled and cooling down are valid no-op plans.
pub fn plan_hopper_push(
    hopper: ContainerView<'_>,
    destination: HopperEndpoint<'_>,
    enabled: bool,
    cooldown_ticks: u32,
    rules: &(impl FurnaceRuleResolver + ?Sized),
) -> Result<HopperTransferPlan, ContainerPlanError> {
    plan_hopper_transfer(hopper, destination, true, enabled, cooldown_ticks, rules)
}

/// Move one item from the first eligible slot of the supplied source into
/// the hopper. The owner verifies the source neighbor and extraction face.
pub fn plan_hopper_pull(
    hopper: ContainerView<'_>,
    source: HopperEndpoint<'_>,
    enabled: bool,
    cooldown_ticks: u32,
    rules: &(impl FurnaceRuleResolver + ?Sized),
) -> Result<HopperTransferPlan, ContainerPlanError> {
    plan_hopper_transfer(hopper, source, false, enabled, cooldown_ticks, rules)
}
