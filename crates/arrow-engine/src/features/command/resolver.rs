use crate::official::OfficialData;
use arrow_game::change::{Reject, RejectCode};
use arrow_game::types::MobEffectId;

/// Immutable command effect classification resolved from the startup registry.
/// This is metadata, never a second owner of gameplay state.
#[derive(Debug, Clone, Copy)]
pub struct CommandMetadata {
    instantaneous: [MobEffectId; 3],
}

impl CommandMetadata {
    /// Verified official 26.3 MobEffects registers HealOrHarmMobEffect for
    /// instant_health/instant_damage and SaturationMobEffect for saturation.
    /// These derive InstantaneousMobEffect. Use actual typed registry IDs,
    /// never guessed numeric IDs or a new file read on the command path.
    pub fn from_official(official: &OfficialData) -> Result<Self, Reject> {
        let id = |name: &str| {
            official.effect_by_name(name).ok_or_else(|| {
                Reject::new(
                    RejectCode::RuleViolation,
                    format!("Required instantaneous effect missing from official registry: {name}"),
                    None,
                )
            })
        };
        let instantaneous = [
            id("minecraft:instant_health")?,
            id("minecraft:instant_damage")?,
            id("minecraft:saturation")?,
        ];
        if instantaneous[0] == instantaneous[1]
            || instantaneous[0] == instantaneous[2]
            || instantaneous[1] == instantaneous[2]
        {
            return Err(Reject::new(
                RejectCode::RuleViolation,
                "Conflicting official instantaneous effect IDs",
                None,
            ));
        }
        Ok(Self { instantaneous })
    }

    pub fn effect_is_instant(&self, official: &OfficialData, effect: MobEffectId) -> Option<bool> {
        official
            .effect_name(effect)
            .map(|_| self.instantaneous.contains(&effect))
    }
}

use crate::features::mining::MiningTables;
use crate::state::{
    player::PlayerStore,
    shared::{GameRuleValue, SharedStore},
    world::WorldState,
};
use arrow_game::types::{
    BlockPos, BlockRead, BlockStateId, ConnGen, GameMode, PlayerId, PlayerRead, Rotation, Vec3d,
};

/// A narrowly borrowed command view over authoritative owners and immutable
/// startup metadata. No duplicated world, player, inventory, or loot state.
pub struct EngineCommandResolver<'a> {
    official: &'a OfficialData,
    world: &'a WorldState,
    players: &'a PlayerStore,
    shared: &'a SharedStore,
    metadata: &'a CommandMetadata,
    loot: &'a MiningTables,
    command_seed: u64,
}

impl<'a> EngineCommandResolver<'a> {
    pub fn new(
        official: &'a OfficialData,
        world: &'a WorldState,
        players: &'a PlayerStore,
        shared: &'a SharedStore,
        metadata: &'a CommandMetadata,
        loot: &'a MiningTables,
        command_seed: u64,
    ) -> Self {
        Self {
            official,
            world,
            players,
            shared,
            metadata,
            loot,
            command_seed,
        }
    }

    /// Resolve the actual destruction loot before constructing a world change.
    /// R-295 / D-009 require rejection for XP-bearing or unclassified blocks,
    /// even if item drops have been disabled. No XP-orb or block-entity loot
    /// authority is available in this N2 command slice.
    fn destroyed_block_items(
        &self,
        pos: BlockPos,
        state: BlockStateId,
        rng: &mut DeterministicRng,
    ) -> Result<Vec<ItemStack>, Reject> {
        let reject = |message: &str| {
            Reject::new(
                RejectCode::RuleViolation,
                message,
                Some(ResyncHint::Block(pos)),
            )
        };
        if self.world.block_state(pos) != Some(state) {
            return Err(Reject::new(
                RejectCode::StalePrecondition,
                "Destroy target state changed or is unavailable",
                Some(ResyncHint::Block(pos)),
            ));
        }
        let block = self
            .official
            .block_id(state)
            .ok_or_else(|| reject("Destroy target has unknown official block classification"))?;
        if self.official.block_name(block).is_none() {
            return Err(reject(
                "Destroy target has unknown official block classification",
            ));
        }
        if self.official.block_drops_experience(block) {
            return Err(reject("Destroy target requires an XP-orb owner"));
        }
        let local = pos
            .local_pos()
            .ok_or_else(|| reject("Destroy target position unavailable"))?;
        let chunk = self
            .world
            .chunk(pos.chunk_pos())
            .ok_or_else(|| reject("Destroy target chunk unavailable"))?;
        if chunk.block_entities().contains_key(&local) {
            return Err(reject(
                "Destroy target requires block-entity loot authority",
            ));
        }
        match self.shared.game_rule("minecraft:block_drops") {
            Some(GameRuleValue::Bool(false)) => return Ok(Vec::new()),
            Some(GameRuleValue::Bool(true)) => {}
            _ => return Err(reject("Official block-drops game rule unavailable")),
        }
        // The official destroy command uses an empty tool, therefore no
        // silk touch, fortune or unbreaking enchantment applies.
        evaluate_mining_loot(
            &self.loot.read(self.official),
            state,
            MiningEnchantments {
                silk_touch: false,
                fortune: 0,
                unbreaking: 0,
            },
            rng,
        )
        .map_err(|error| {
            Reject::new(
                RejectCode::RuleViolation,
                format!("Official destroy loot unavailable: {error:?}"),
                Some(ResyncHint::Block(pos)),
            )
        })
    }
}

impl BlockRead for EngineCommandResolver<'_> {
    fn block_state(&self, pos: BlockPos) -> Option<BlockStateId> {
        self.world.block_state(pos)
    }
}

impl PlayerRead for EngineCommandResolver<'_> {
    fn player_position(&self, id: PlayerId) -> Option<Vec3d> {
        self.players.player_position(id)
    }

    fn player_rotation(&self, id: PlayerId) -> Option<Rotation> {
        self.players.player_rotation(id)
    }

    fn player_game_mode(&self, id: PlayerId) -> Option<GameMode> {
        self.players.player_game_mode(id)
    }

    fn player_allow_flight(&self, id: PlayerId) -> Option<bool> {
        self.players.player_allow_flight(id)
    }

    fn player_is_flying(&self, id: PlayerId) -> Option<bool> {
        self.players.player_is_flying(id)
    }

    fn player_conn_gen(&self, id: PlayerId) -> Option<ConnGen> {
        self.players.player_conn_gen(id)
    }
}

use arrow_game::change::ResyncHint;
use arrow_game::command::{CommandDrop, CommandResolver};
use arrow_game::drops::{block_drop_velocity, player_toss_velocity};
use arrow_game::item::{InventoryBox, ItemStack};
use arrow_game::mining::{MiningEnchantments, block_drop_position, evaluate_mining_loot};
use arrow_game::types::{DeterministicRng, ItemId, ItemRead};

impl CommandResolver for EngineCommandResolver<'_> {
    fn has_permission(&self, issuer: Option<PlayerId>, permission: &str) -> bool {
        if permission != "minecraft:command_level/gamemasters" {
            return false;
        }
        match issuer {
            None => true, // the explicit trusted console source only
            Some(player) => self.players.get(player).is_some() && self.shared.is_operator(player),
        }
    }

    fn resolve_player(&self, issuer: Option<PlayerId>, target: &str) -> Option<PlayerId> {
        if target == "@s" {
            return issuer.filter(|id| self.players.get(*id).is_some());
        }
        self.players.by_name(target).map(|(id, _)| id)
    }

    fn resolve_block(&self, name: &str) -> Option<BlockStateId> {
        self.official.block_state_by_name(name)
    }

    fn is_air(&self, state: BlockStateId) -> Option<bool> {
        let block = self.official.block_id(state)?;
        Some(self.official.tag_contains("minecraft:air", block))
    }

    fn destroyed_block_drops(
        &self,
        pos: BlockPos,
        state: BlockStateId,
    ) -> Result<Vec<CommandDrop>, Reject> {
        let mut rng = DeterministicRng::from_seed(self.command_seed);
        let items = self.destroyed_block_items(pos, state, &mut rng)?;
        Ok(items
            .into_iter()
            .map(|item| CommandDrop {
                item,
                position: block_drop_position(pos, &mut rng),
                velocity: block_drop_velocity(&mut rng),
                pickup_delay_ticks: 10,
            })
            .collect())
    }

    fn resolve_item(&self, name: &str) -> Option<(ItemId, u16)> {
        let item = self.official.item_by_name(name)?;
        Some((item, self.official.max_stack_size(item)?))
    }

    fn resolve_effect(&self, name: &str) -> Option<MobEffectId> {
        self.official.effect_by_name(name)
    }

    fn effect_is_instant(&self, effect: MobEffectId) -> Option<bool> {
        self.metadata.effect_is_instant(self.official, effect)
    }

    fn inventory_box(&self, player: PlayerId) -> Option<&InventoryBox> {
        self.players.get(player).map(|record| record.inventory())
    }

    fn give_overflow_drop(
        &self,
        player: PlayerId,
        item: &ItemStack,
    ) -> Result<CommandDrop, Reject> {
        let record = self.players.get(player).ok_or_else(|| {
            Reject::new(
                RejectCode::StalePrecondition,
                "Give target no longer connected",
                Some(ResyncHint::PlayerInventory(player)),
            )
        })?;
        let max = self.official.max_stack_size(item.item).ok_or_else(|| {
            Reject::new(
                RejectCode::RuleViolation,
                "Give drop item data unavailable",
                None,
            )
        })?;
        if item.count == 0 || item.count > max {
            return Err(Reject::new(
                RejectCode::InvalidInput,
                "Invalid give overflow stack",
                None,
            ));
        }
        let source = record.position();
        let position = Vec3d {
            x: source.x,
            y: record.eye_y() - f64::from(0.3_f32),
            z: source.z,
        };
        let mut rng = DeterministicRng::from_seed(self.command_seed);
        let velocity = player_toss_velocity(record.rotation(), &mut rng).ok_or_else(|| {
            Reject::new(
                RejectCode::RuleViolation,
                "Give drop rotation unavailable",
                None,
            )
        })?;
        if !position.is_finite() {
            return Err(Reject::new(
                RejectCode::RuleViolation,
                "Give drop position unavailable",
                None,
            ));
        }
        // N2 intentionally uses same-input deterministic motion. Owner affinity
        // belongs to the actual ChangeTx@v3 pure planner migration, not this view.
        Ok(CommandDrop {
            item: item.clone(),
            position,
            velocity,
            pickup_delay_ticks: 0,
        })
    }
}
