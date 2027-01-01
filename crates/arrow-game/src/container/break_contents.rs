//! Vanilla container break scatter; no state mutation or hidden RNG.
use super::{
    ContainerItemRead, ContainerPlanError, ContainerTarget, ContainerTransferPlan, ContainerView,
    stack_limit,
};
use crate::{
    item::ItemStack,
    types::{DeterministicRng, Vec3d},
};

#[derive(Debug)]
pub struct ContainerContentDrop {
    pub item: ItemStack,
    pub position: Vec3d,
    pub velocity: Vec3d,
}

#[derive(Debug)]
pub struct ContainerBreakContents {
    pub transfer: ContainerTransferPlan,
    pub drops: Vec<ContainerContentDrop>,
}

fn next_double(rng: &mut DeterministicRng) -> f64 {
    (rng.next_u64() >> 11) as f64 * (1.0 / ((1_u64 << 53) as f64))
}

fn triangle(rng: &mut DeterministicRng, mean: f64) -> f64 {
    // Pinned MC RandomSource.triangle(mean, deviation): mean + deviation *
    // (nextDouble() - nextDouble()). Containers passes this exact double.
    mean + 0.11485000171139836 * (next_double(rng) - next_double(rng))
}

/// Pinned 26.3 Containers.dropContents/dropItemStack: every physical slot
/// draws one position (including empty slots); split into [10,30] items,
/// clamped to the remainder. One position per original stack, independent
/// triangular velocities per split. Item width=.25, constructor pickup delay=0.
/// The deterministic engine stream replaces vanilla's world random source.
pub fn plan_container_break_contents(
    view: ContainerView<'_>,
    rules: &impl ContainerItemRead,
    rng: &mut DeterministicRng,
) -> Result<ContainerBreakContents, ContainerPlanError> {
    let ContainerTarget::Container(pos) = view.target else {
        return Err(ContainerPlanError::InvalidTarget);
    };
    let mut trial = rng.clone();
    let mut transfer = ContainerTransferPlan::default();
    transfer.expect(view)?;
    let mut drops = Vec::new();
    for index in 0..view.slots.capacity() {
        let position = Vec3d::new(
            f64::from(pos.x) + next_double(&mut trial) * 0.75 + 0.125,
            f64::from(pos.y) + next_double(&mut trial) * 0.75,
            f64::from(pos.z) + next_double(&mut trial) * 0.75 + 0.125,
        );
        let Some(stack) = view.read(index)? else {
            continue;
        };
        stack_limit(rules, stack)?;
        transfer.write(view, index, None)?;
        let mut remaining = stack.count;
        while remaining > 0 {
            let count = remaining.min((trial.gen_range_u32(21) + 10) as u16);
            remaining -= count;
            drops.push(ContainerContentDrop {
                item: ItemStack {
                    count,
                    ..stack.clone()
                },
                position,
                velocity: Vec3d::new(
                    triangle(&mut trial, 0.0),
                    triangle(&mut trial, 0.2),
                    triangle(&mut trial, 0.0),
                ),
            });
        }
    }
    *rng = trial;
    Ok(ContainerBreakContents { transfer, drops })
}
