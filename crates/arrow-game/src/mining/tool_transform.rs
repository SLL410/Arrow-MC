use super::{
    ClickedFace, DurabilityCost, HeldToolDamage, MiningEnchantments, ToolTransformInput,
    apply_unbreaking, within_reach,
};
use crate::change::{
    MutationCause, PlannedTx, PlannedTxBuilder, PreEventSpec, Precondition, PublishHint, Reject,
    RejectCode, ResyncHint, StateOp,
};
use crate::item::InventoryRead;
use crate::types::{BlockRead, BlockStateId, DeterministicRng, GameMode, ItemId, ToolKind};

/// A supported N2 transformer compiled from official transformer rules. The
/// replacement includes copied block-state properties (e.g. a stripped log's
/// axis), not merely an arbitrary block ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedTransform {
    pub kind: ToolKind,
    pub replacement: BlockStateId,
    pub requires_air_above: bool,
    pub damage_per_use: u32,
}

/// Implemented by the engine's immutable official data adapter. Only actual
/// supported strip/till/flatten transformations return Some; the full axe
/// copper and rooted-dirt loot behaviors are separate domain work.
pub trait TransformRead {
    fn transform(&self, tool: ItemId, original: BlockStateId) -> Option<ResolvedTransform>;
    fn is_air(&self, state: BlockStateId) -> bool;
}

fn reject(input: ToolTransformInput, code: RejectCode, message: &str) -> Reject {
    Reject::new(code, message, Some(ResyncHint::Block(input.target)))
}

#[expect(
    clippy::too_many_lines,
    reason = "existing exhaustive operation path, split at the next owner change"
)]
pub fn plan_tool_transform(
    input: ToolTransformInput,
    blocks: &(impl BlockRead + ?Sized),
    inventory: &(impl InventoryRead + ?Sized),
    rules: &(impl TransformRead + ?Sized),
    damage: Option<HeldToolDamage>,
    enchantments: MiningEnchantments,
    mut rng: DeterministicRng,
) -> Result<PlannedTx, Reject> {
    let actor = input.actor;
    if !input.may_use
        || actor.game_mode == GameMode::Spectator
        || !within_reach(actor, input.target)
    {
        return Err(reject(
            input,
            RejectCode::PermissionDenied,
            "tool use is not permitted",
        ));
    }
    if inventory.revision() != actor.inventory_rev
        || inventory.held_slot() != actor.held_slot
        || inventory.tool_swap_epoch() != actor.tool_epoch
        || blocks.block_state(input.target) != Some(input.block_state)
    {
        return Err(reject(
            input,
            RejectCode::StalePrecondition,
            "tool or block changed",
        ));
    }
    let tool = inventory
        .held_item()
        .ok_or_else(|| reject(input, RejectCode::RuleViolation, "no held tool"))?;
    let transform = rules
        .transform(tool.item, input.block_state)
        .ok_or_else(|| {
            reject(
                input,
                RejectCode::RuleViolation,
                "no supported official transform",
            )
        })?;
    if transform.replacement == input.block_state || transform.damage_per_use == 0 {
        return Err(reject(
            input,
            RejectCode::InvalidInput,
            "invalid official transform",
        ));
    }
    let above = match transform.kind {
        ToolKind::Axe => {
            if transform.requires_air_above {
                return Err(reject(
                    input,
                    RejectCode::InvalidInput,
                    "invalid strip rule",
                ));
            }
            None
        }
        ToolKind::Hoe | ToolKind::Shovel => {
            if !transform.requires_air_above || input.face == ClickedFace::Down {
                return Err(reject(
                    input,
                    RejectCode::RuleViolation,
                    "till/flatten requires valid clicked face",
                ));
            }
            let pos = input.target.offset(0, 1, 0).ok_or_else(|| {
                reject(
                    input,
                    RejectCode::InvalidInput,
                    "above-block position overflow",
                )
            })?;
            let state = blocks.block_state(pos).ok_or_else(|| {
                reject(input, RejectCode::RuleViolation, "above block unavailable")
            })?;
            if !rules.is_air(state) {
                return Err(reject(
                    input,
                    RejectCode::RuleViolation,
                    "above block is not air",
                ));
            }
            Some((pos, state))
        }
        ToolKind::Hand | ToolKind::Pickaxe | ToolKind::Sword | ToolKind::Shears => {
            return Err(reject(
                input,
                RejectCode::RuleViolation,
                "unsupported transform tool",
            ));
        }
    };

    let mut builder = PlannedTxBuilder::new(MutationCause::PlayerAction);
    builder
        .require(Precondition::ConnGenIs {
            player: actor.player,
            expected: actor.conn_gen,
        })
        .require(Precondition::PlayerAbilitiesAre {
            player: actor.player,
            mode: actor.game_mode,
            allow_flight: actor.allow_flight,
        })
        .require(Precondition::InventoryRevIs {
            player: actor.player,
            expected: actor.inventory_rev,
        })
        .require(Precondition::ToolEpochIs {
            player: actor.player,
            slot: actor.held_slot,
            expected: actor.tool_epoch,
        })
        .require(Precondition::BlockStateIs {
            pos: input.target,
            expected: input.block_state,
        })
        .resync(ResyncHint::Block(input.target))
        .pre_event(PreEventSpec {
            name: "PlayerInteract".into(),
        })
        .packet_hint(PublishHint::Resync(ResyncHint::Block(input.target)));
    if let Some((pos, state)) = above {
        builder.require(Precondition::BlockStateIs {
            pos,
            expected: state,
        });
    }
    builder.push(StateOp::SetBlock {
        pos: input.target,
        state: transform.replacement,
    })?;
    if actor.game_mode != GameMode::Creative {
        let tool = damage.ok_or_else(|| {
            reject(
                input,
                RejectCode::InvalidInput,
                "missing official durability metadata",
            )
        })?;
        if enchantments.unbreaking > 255 {
            return Err(reject(
                input,
                RejectCode::InvalidInput,
                "invalid Unbreaking level",
            ));
        }
        let cost = (!tool.unbreakable && tool.max_damage != 0)
            .then_some(DurabilityCost {
                delta: transform.damage_per_use,
                max_damage: tool.max_damage,
            })
            .and_then(|cost| apply_unbreaking(cost, enchantments.unbreaking, false, &mut rng));
        if let Some(cost) = cost {
            builder.push(StateOp::DamagePlayerHeldTool {
                player: actor.player,
                delta: cost.delta,
                max_damage: cost.max_damage,
            })?;
            builder.packet_hint(PublishHint::Resync(ResyncHint::PlayerInventory(
                actor.player,
            )));
        }
    }
    Ok(builder.build())
}
