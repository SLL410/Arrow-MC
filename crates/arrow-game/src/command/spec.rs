use crate::change::{PlannedTx, Reject};
use crate::item::{InventoryBox, InventoryRead, ItemStack};
use crate::types::{BlockRead, BlockStateId, ItemId, MobEffectId, PlayerId, PlayerRead, Vec3d};

/// The gamemasters command-level requirement in the official 26.3 command tree.
pub(super) const GAMEMASTERS: &str = "minecraft:command_level/gamemasters";

/// An actual planned loot/overflow drop, with placement and pickup delay supplied
/// by the shared drop rule. It is not a spawned entity or a commit receipt.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandDrop {
    pub item: ItemStack,
    pub position: Vec3d,
    pub velocity: Vec3d,
    pub pickup_delay_ticks: u32,
}

/// Pure command-side read view. Resolution belongs to the official-data and
/// player owners; this interface cannot apply a mutation.
pub trait CommandResolver: BlockRead + PlayerRead {
    fn has_permission(&self, issuer: Option<PlayerId>, permission: &str) -> bool;
    fn resolve_player(&self, issuer: Option<PlayerId>, target: &str) -> Option<PlayerId>;
    fn resolve_block(&self, name: &str) -> Option<BlockStateId>;
    /// Distinguishes all actual air states, including cave/void air, from unknown states.
    fn is_air(&self, state: BlockStateId) -> Option<bool>;
    /// Evaluates the actual block loot and drop rule using a deterministic,
    /// read-only command context; unavailable data must be rejected, not replaced.
    fn destroyed_block_drops(&self, pos: crate::types::BlockPos, state: BlockStateId) -> Result<Vec<CommandDrop>, Reject>;
    fn resolve_item(&self, name: &str) -> Option<(ItemId, u16)>;
    fn resolve_effect(&self, name: &str) -> Option<MobEffectId>;
    fn effect_is_instant(&self, effect: MobEffectId) -> Option<bool>;
    /// Borrow the player's sealed inventory without copying state or exposing a write.
    fn inventory_box(&self, player: PlayerId) -> Option<&InventoryBox>;
    /// Resolve actual placement/motion for an overflow stack using deterministic
    /// command context. The Wave 2 adapter uses the official eye-Y spawn offset
    /// and `crate::drops::player_toss_velocity`; `/give` has zero pickup delay,
    /// not the ordinary player-toss delay. The returned stack must match exactly.
    /// Official `setTarget(player_uuid)` pickup affinity is a Wave 2 optional
    /// `pickup_owner` extension (R-077), not represented or claimed in Wave 1.
    fn give_overflow_drop(&self, player: PlayerId, item: &ItemStack) -> Result<CommandDrop, Reject>;
}

impl dyn CommandResolver + '_ {
    pub(super) fn inventory(&self, player: PlayerId) -> Option<&dyn InventoryRead> {
        self.inventory_box(player).map(|inventory| inventory as &dyn InventoryRead)
    }
}

/// Tokenized input handed to a command planner after dispatch and permission checking.
pub struct CommandInput<'a> {
    pub(super) issuer: Option<PlayerId>,
    pub(super) args: &'a [&'a str],
}

#[derive(Clone, Copy)]
pub struct CommandSpec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub permission: &'static str,
    pub usage: &'static str,
    pub execute: fn(&CommandInput<'_>, &dyn CommandResolver) -> Result<PlannedTx, Reject>,
}

macro_rules! commands {
    ($($command:ident),+ $(,)?) => {
        $(mod $command;)+
        pub(super) const SPECS: &[super::spec::CommandSpec] = &[$($command::SPEC),+];
    };
}
pub(super) use commands;

macro_rules! command_groups {
    ($($group:ident),+ $(,)?) => {
        $(mod $group;)+
        const GROUPS: &[&[spec::CommandSpec]] = &[$($group::SPECS),+];
    };
}
pub(super) use command_groups;

pub(super) fn target(
    input: &CommandInput<'_>,
    resolver: &dyn CommandResolver,
    name: Option<&str>,
) -> Option<PlayerId> {
    match name {
        Some("@s") | None => input.issuer,
        Some(name) => resolver.resolve_player(input.issuer, name),
    }
}

/// Relative positions require an actual command source position; a console
/// command without a position cannot silently acquire an invented origin.
pub(super) fn coordinate(token: &str, origin: Option<f64>, center: bool) -> Option<f64> {
    let value = match token.strip_prefix('~') {
        Some(offset) => origin? + if offset.is_empty() { 0.0 } else { offset.parse::<f64>().ok()? },
        None => {
            let value = token.parse::<f64>().ok()?;
            if center && !token.contains('.') { value + 0.5 } else { value }
        }
    };
    value.is_finite().then_some(value)
}

pub(super) fn block_coordinate(token: &str, origin: Option<f64>) -> Option<i32> {
    if token.starts_with('~') {
        let value = coordinate(token, origin, false)?.floor();
        (value >= f64::from(i32::MIN) && value <= f64::from(i32::MAX)).then_some(value as i32)
    } else {
        token.parse::<i32>().ok()
    }
}

pub(super) fn invalid(message: impl Into<String>) -> Reject {
    Reject::new(crate::change::RejectCode::InvalidInput, message, None)
}

pub(super) fn rule(message: impl Into<String>) -> Reject {
    Reject::new(crate::change::RejectCode::RuleViolation, message, None)
}

pub(super) fn connected_target(
    input: &CommandInput<'_>,
    resolver: &dyn CommandResolver,
    name: Option<&str>,
) -> Result<(PlayerId, crate::types::ConnGen), Reject> {
    let player = target(input, resolver, name).ok_or_else(|| invalid("Player target not found"))?;
    let generation = resolver.player_conn_gen(player).ok_or_else(|| rule("Player is not connected"))?;
    Ok((player, generation))
}
