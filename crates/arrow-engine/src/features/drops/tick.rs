use std::collections::BTreeMap;

use crate::features::inventory::{ItemWireError, effective_max_stack, game_to_wire_stack};
use crate::flow::{
    CommitExecutor, FlowApplied, FlowOutcome, FlowReadView, FlowRunner, PostEventHook, PreEventHook,
};
use crate::official::OfficialData;
use crate::publish::{
    PublishError, PublishReport, PublishSink, Recipient, RecipientRead, SpatialPublishStats,
    VISIBILITY_RADIUS, publish_pickup_animation,
};
use crate::state::world::{SpatialCellGrid, SpatialError, SpatialId};
use crate::state::{entity::DropEntityRecord, player::PlayerRecord};
use arrow_game::change::{
    MutationCause, PlannedTx, PlannedTxBuilder, Precondition, Reject, RejectCode, ResyncHint,
    StateOp,
};
use arrow_game::drops::{DropEntitySnapshot, DropPickupInput, plan_drop_merge, plan_drop_pickup};
use arrow_game::item::InventoryRead;
use arrow_game::types::{EntityKey, GameMode, PlayerId, Vec3d};
use arrow_protocol::packets::play_s2c_combat_effects::TakeItemEntityS2C;
use arrow_protocol::{ProtocolError, ProtocolState};
use arrow_world::collision::WorldAabb;
use glam::DVec3;

/// Called with fresh snapshots during DropTickAndMerge, immediately before the
/// transaction is run. R-074 forbids retaining/replaying this plan across
/// motion or timer updates; EntityAlive and DropStackIs fence both stacks.
fn plan_merge_transaction(
    first: &DropEntitySnapshot,
    second: &DropEntitySnapshot,
    max_stack: u16,
) -> Result<Option<PlannedTx>, Reject> {
    let Some(plan) = plan_drop_merge(first, second, max_stack) else {
        return Ok(None);
    };
    let mut tx = PlannedTxBuilder::new(MutationCause::Tick);
    for before in [&plan.survivor_before, &plan.donor_before] {
        tx.require(Precondition::EntityAlive {
            entity: before.entity,
        });
        tx.require(Precondition::DropStackIs {
            entity: before.entity,
            expected: before.stack.clone(),
        });
    }
    tx.push(StateOp::SetDropStack {
        entity: plan.survivor_after.entity,
        item: plan.survivor_after.stack,
        pickup_delay_ticks: Some(plan.survivor_after.pickup_delay),
        age_ticks: Some(i32::from(plan.survivor_after.age)),
    })?;
    match plan.donor_after {
        Some(after) => {
            tx.push(StateOp::SetDropStack {
                entity: after.entity,
                item: after.stack,
                pickup_delay_ticks: Some(after.pickup_delay),
                age_ticks: Some(i32::from(after.age)),
            })?;
        }
        None => {
            tx.push(StateOp::DespawnEntity {
                entity: plan.donor_before.entity,
            })?;
        }
    }
    Ok(Some(tx.build()))
}

/// Enumerate only nearby entity keys from the actual W9 single spatial index.
/// The caller reads fresh owner snapshots before each same-tick merge. Lower
/// keys already had their opportunity as the deterministic survivor.
fn merge_candidates(
    spatial: &SpatialCellGrid,
    drop: &DropEntitySnapshot,
) -> Result<Vec<EntityKey>, SpatialError> {
    Ok(spatial
        .query_radius(drop.position, 0.5)?
        .entries
        .into_iter()
        .filter_map(|entry| match entry.id {
            SpatialId::Entity(key) if key.id > drop.entity.id => Some(key),
            _ => None,
        })
        .collect())
}

/// Apply the real owner-affinity condition before using the pure W6 merge
/// calculation. The official ItemEntity.tryToMerge compares target identity;
/// W1 owns the N2 target representation, not this feature.
fn plan_owner_merge(
    first: &DropEntityRecord,
    second: &DropEntityRecord,
    max_stack: u16,
) -> Result<Option<PlannedTx>, Reject> {
    if first.pickup_owner != second.pickup_owner
        || first.age_ticks == -32768
        || second.age_ticks == -32768
        || first.age_ticks >= 6000
        || second.age_ticks >= 6000
    {
        return Ok(None);
    }
    if first.age_ticks < 0 || second.age_ticks < 0 {
        return Err(Reject::new(
            RejectCode::InvalidInput,
            "invalid drop age",
            None,
        ));
    }
    let (Some(first), Some(second)) = (first.snapshot(), second.snapshot()) else {
        return Err(Reject::new(
            RejectCode::InvalidInput,
            "live drop has unrepresentable ordinary N2 age",
            None,
        ));
    };
    plan_merge_transaction(&first, &second, max_stack)
}

/// This helper is used only after authoritative contact eligibility. It adds
/// owner and spectator gating to the W6 planner, whose CAS and shared
/// InventoryBox planner perform the inventory/drop conservation atomically.
fn plan_contact_pickup(
    player: PlayerId,
    record: &PlayerRecord,
    drop: &DropEntityRecord,
    max_stack: u16,
    resync: ResyncHint,
) -> Result<Option<PlannedTx>, Reject> {
    if record.mode() == GameMode::Spectator
        || drop.pickup_owner.is_some_and(|owner| owner != player)
        || drop.pickup_delay_ticks != 0
        || drop.age_ticks >= 6000
        || !pickup_contact(record.world_aabb(), drop.pos)
    {
        return Ok(None);
    }
    if drop.age_ticks == -32768 {
        return plan_infinite_pickup(player, record, drop, max_stack, resync);
    }
    if drop.age_ticks < 0 {
        return Err(Reject::new(
            RejectCode::InvalidInput,
            "invalid drop age",
            Some(resync),
        ));
    }
    let snapshot = drop.snapshot().ok_or_else(|| {
        Reject::new(
            RejectCode::InvalidInput,
            "live drop snapshot is not representable",
            Some(resync),
        )
    })?;
    plan_drop_pickup(
        DropPickupInput {
            player,
            conn_gen: record.conn_gen(),
            drop: &snapshot,
            max_stack,
        },
        record.inventory(),
    )
}

// Official 26.3 EntityTypes.ITEM sized(0.25f, 0.25f), and D-007's
// Player.aiStep non-vehicle AABB inflation. The player box itself must be
// provided by the actual owner; this code does not invent a player pose.
const ITEM_WIDTH: f64 = 0.25;
const ITEM_HEIGHT: f64 = 0.25;
const PICKUP_INFLATION: DVec3 = DVec3::new(1.0, 0.5, 1.0);

fn valid_bounds(bounds: WorldAabb) -> bool {
    bounds.min.is_finite() && bounds.max.is_finite() && bounds.min.cmplt(bounds.max).all()
}

fn pickup_volume(player: WorldAabb) -> WorldAabb {
    WorldAabb::new(player.min - PICKUP_INFLATION, player.max + PICKUP_INFLATION)
}

fn pickup_contact(player: WorldAabb, drop_position: Vec3d) -> bool {
    if !valid_bounds(player) || !drop_position.is_finite() {
        return false;
    }
    let foot = DVec3::new(drop_position.x, drop_position.y, drop_position.z);
    pickup_volume(player).intersects(&WorldAabb::from_foot_pos(foot, ITEM_WIDTH, ITEM_HEIGHT))
}

/// SpatialCellGrid stores entity foot positions. Expand the actual player
/// contact volume by the item half-width and downward item height, then query
/// its circumscribed sphere. Each returned entity still requires the exact
/// AABB intersection and fresh owner/connection eligibility check.
fn pickup_candidates(
    spatial: &SpatialCellGrid,
    player: WorldAabb,
) -> Result<Vec<EntityKey>, SpatialError> {
    if !valid_bounds(player) {
        return Err(SpatialError::InvalidPosition);
    }
    let contact = pickup_volume(player);
    let min = contact.min - DVec3::new(ITEM_WIDTH * 0.5, ITEM_HEIGHT, ITEM_WIDTH * 0.5);
    let max = contact.max + DVec3::new(ITEM_WIDTH * 0.5, 0.0, ITEM_WIDTH * 0.5);
    let center = (min + max) * 0.5;
    let radius = (max - center).length();
    Ok(spatial
        .query_radius(Vec3d::new(center.x, center.y, center.z), radius)?
        .entries
        .into_iter()
        .filter_map(|entry| match entry.id {
            SpatialId::Entity(key) => Some(key),
            SpatialId::Player(_) => None,
        })
        .collect())
}

/// D-007 signed timer rule, consumed by the typed v3 TickDropTimers op.
/// The owner preserves the actual -32768 sentinel instead of casting it to
/// a synthetic Wave1 ordinary-age snapshot.
#[derive(Debug, PartialEq, Eq)]
enum DropTimerStep {
    Expire,
    InvalidTimer,
    Keep {
        age_ticks: i32,
        pickup_delay_ticks: u16,
    },
}

fn advance_drop_timers(age_ticks: i32, pickup_delay_ticks: u16) -> DropTimerStep {
    if (age_ticks != -32768 && !(0..=6000).contains(&age_ticks)) || pickup_delay_ticks > 32767 {
        return DropTimerStep::InvalidTimer;
    }
    if age_ticks >= 5999 {
        return DropTimerStep::Expire;
    }
    let age_ticks = if age_ticks == -32768 {
        age_ticks
    } else {
        age_ticks + 1
    };
    let pickup_delay_ticks = if pickup_delay_ticks == 32767 {
        pickup_delay_ticks
    } else {
        pickup_delay_ticks.saturating_sub(1)
    };
    DropTimerStep::Keep {
        age_ticks,
        pickup_delay_ticks,
    }
}

/// R-206/R-210 special case: the signed infinite owner age must never be
/// converted to a synthetic u16 snapshot just to enter the Wave1 planner.
/// Called only after the live owner proves the -32768 sentinel and D-007
/// contact/affinity. The exact shared InventoryBox planner is still the sole
/// source of insertion decisions, and a partial pickup leaves age unchanged.
fn plan_infinite_pickup(
    player: PlayerId,
    record: &PlayerRecord,
    drop: &DropEntityRecord,
    max_stack: u16,
    resync: ResyncHint,
) -> Result<Option<PlannedTx>, Reject> {
    if drop.pickup_delay_ticks != 0
        || drop.stack.count == 0
        || drop.stack.count > max_stack
        || !drop.pos.is_finite()
    {
        return Err(Reject::new(
            RejectCode::InvalidInput,
            "invalid infinite-age pickup input or effective stack limit",
            Some(resync),
        ));
    }
    let inventory = record.inventory();
    let (changes, remainder) = inventory
        .plan_give_item(drop.stack.clone(), max_stack)
        .map_err(|error| {
            Reject::new(
                RejectCode::RuleViolation,
                format!("cannot plan infinite-age pickup: {error:?}"),
                Some(resync.clone()),
            )
        })?;
    let remaining = remainder.as_ref().map_or(0, |item| item.count);
    // Full inventory is an ordinary contact no-op, for both finite and
    // infinite-age drops. No transaction (or resync hint) is produced.
    if changes.is_empty() && remainder.as_ref() == Some(&drop.stack) {
        return Ok(None);
    }
    if changes.is_empty() || remaining >= drop.stack.count {
        return Err(Reject::new(
            RejectCode::RuleViolation,
            "inventory has no capacity for this drop",
            Some(resync),
        ));
    }
    if let Some(item) = &remainder
        && (item.count == 0
            || item.item != drop.stack.item
            || item.components != drop.stack.components)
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
            player,
            expected: record.conn_gen(),
        })
        .require(Precondition::InventoryRevIs {
            player,
            expected: inventory.revision(),
        })
        .require(Precondition::EntityAlive { entity: drop.key })
        .require(Precondition::DropStackIs {
            entity: drop.key,
            expected: drop.stack.clone(),
        });
    for (slot, item) in changes {
        tx.push(StateOp::SetPlayerSlot {
            player,
            slot,
            item: Some(item),
        })?;
    }
    match remainder {
        Some(item) => {
            tx.push(StateOp::SetDropStack {
                entity: drop.key,
                item,
                pickup_delay_ticks: None,
                age_ticks: None,
            })?;
        }
        None => {
            tx.push(StateOp::DespawnEntity { entity: drop.key })?;
        }
    }
    Ok(Some(tx.build()))
}

/// An operational interruption is distinct from isolated item conversion
/// failures or an ordinary full-inventory contact. Never retry an uncertain op.
#[derive(Debug)]
pub enum DropTickInterruption {
    Flow(Box<FlowOutcome>),
    Plan(Reject),
    Spatial(SpatialError),
    InvalidCommittedPickup,
    InvalidCommittedTimer,
    InvalidCommittedMotion,
}

#[must_use = "account for isolated drops, interruptions, rejected pickups and publication results"]
#[derive(Debug, Default)]
pub struct DropTickReport {
    /// Applied routine age/pickup-delay changes; not structural mutations.
    pub timer_updates: usize,
    /// Applied, verified motion postimages (not planned or unchanged motions).
    pub motion_updates: usize,
    /// Applied despawns, merge transactions and pickup transactions.
    pub expired: usize,
    pub merges: usize,
    pub pickups: usize,
    pub items_picked_up: u64,
    /// Distinct drop keys isolated by conversion or a local timer/motion rejection.
    pub skipped_invalid_drops: u64,
    /// First conversion failure per key. The other drops remain eligible.
    pub invalid_drop_errors: BTreeMap<EntityKey, ItemWireError>,
    /// First actual local timer/motion rejection per key. Never includes an
    /// uncertain or already-applied transaction.
    pub isolated_drop_rejections: BTreeMap<EntityKey, Reject>,
    pub rejected_pickups: Vec<Reject>,
    pub pickup_publications: Vec<Result<PublishReport, PublishError>>,
    /// Actual recipient-specific framing failures discovered before enqueue.
    /// The connection owner closes only these exact generations.
    pub pickup_recipient_faults: Vec<(Recipient, PublishError)>,
    pub interrupted: Option<DropTickInterruption>,
}

impl DropTickReport {
    /// Structural changes here request a drop save; the generic entity
    /// receipt owns dirty marking for committed motion and spawns. Periodic
    /// checkpoints and shutdown preserve routine timers without per-tick saves.
    pub fn has_structural_mutations(&self) -> bool {
        self.expired > 0 || self.merges > 0 || self.pickups > 0
    }

    pub(super) fn is_isolated(&self, key: EntityKey) -> bool {
        self.invalid_drop_errors.contains_key(&key)
            || self.isolated_drop_rejections.contains_key(&key)
    }

    fn isolate_invalid_drop(&mut self, key: EntityKey, error: ItemWireError) {
        let first = !self.is_isolated(key);
        if let std::collections::btree_map::Entry::Vacant(entry) =
            self.invalid_drop_errors.entry(key)
        {
            entry.insert(error);
            if first {
                self.skipped_invalid_drops += 1;
            }
        }
    }

    pub(super) fn isolate_rejected_drop(&mut self, key: EntityKey, reject: Reject) {
        let first = !self.is_isolated(key);
        if let std::collections::btree_map::Entry::Vacant(entry) =
            self.isolated_drop_rejections.entry(key)
        {
            tracing::warn!(?key, ?reject, "isolated rejected drop tick");
            entry.insert(reject);
            if first {
                self.skipped_invalid_drops += 1;
            }
        }
    }
}

// Bound each atomic timer transaction and its fault footprint. All keys
// remain in the original deterministic drop-owner order.
const TIMER_BATCH_KEYS: usize = 64;

#[derive(Clone, Copy)]
struct TimerPostimage {
    key: EntityKey,
    timers: Option<(i32, u16)>, // None is a real expiry/despawn.
}

struct TimerBatch {
    plan: PlannedTx,
    expected: Vec<TimerPostimage>,
}

fn plan_timer_batch(
    executor: &CommitExecutor<'_>,
    keys: &[EntityKey],
    report: &mut DropTickReport,
) -> Result<Option<TimerBatch>, DropTickInterruption> {
    let mut tx = PlannedTxBuilder::new(MutationCause::Tick);
    let mut expected = Vec::with_capacity(keys.len());
    for key in keys {
        if report.is_isolated(*key) {
            continue;
        }
        let Some(drop) = executor.entities().get(*key) else {
            continue;
        };
        let (operation, timers) = match advance_drop_timers(drop.age_ticks, drop.pickup_delay_ticks)
        {
            DropTimerStep::InvalidTimer => {
                report.isolate_rejected_drop(
                    *key,
                    Reject::new(RejectCode::InvalidInput, "invalid live drop timer", None),
                );
                continue;
            }
            DropTimerStep::Expire => (StateOp::DespawnEntity { entity: *key }, None),
            DropTimerStep::Keep {
                age_ticks,
                pickup_delay_ticks,
            } => {
                if age_ticks == drop.age_ticks && pickup_delay_ticks == drop.pickup_delay_ticks {
                    continue;
                }
                (
                    StateOp::TickDropTimers {
                        entity: *key,
                        age_ticks,
                        pickup_delay_ticks,
                    },
                    Some((age_ticks, pickup_delay_ticks)),
                )
            }
        };
        tx.push(operation).map_err(DropTickInterruption::Plan)?;
        // No event or other owner can interleave with the fresh timer plan
        // and commit. EntityAlive fences the exact generation. Retain the
        // structural expiry stack CAS, not an unnecessary clone for timer-only
        // evolution (the backend still owns its atomic staged-record copy).
        tx.require(Precondition::EntityAlive { entity: *key });
        if timers.is_none() {
            tx.require(Precondition::DropStackIs {
                entity: *key,
                expected: drop.stack.clone(),
            });
        }
        expected.push(TimerPostimage { key: *key, timers });
    }
    Ok((!expected.is_empty()).then(|| TimerBatch {
        plan: tx.build(),
        expected,
    }))
}

/// A rejected transaction has no installed postimage. Only explicitly local
/// typed rejections qualify for per-drop re-planning/isolation; untyped
/// backend/reservation/invariant faults still take the original fatal path.
pub(super) fn local_drop_rejection(reject: &Reject) -> bool {
    matches!(
        reject.code,
        RejectCode::InvalidInput | RejectCode::StalePrecondition | RejectCode::IsolatedFootprint
    )
}

fn account_timer_postimages(
    executor: &CommitExecutor<'_>,
    applied: FlowApplied,
    expected: &[TimerPostimage],
    report: &mut DropTickReport,
) -> Result<(), DropTickInterruption> {
    let mut valid = applied.cause() == MutationCause::Tick
        && applied.footprint().entities().len() == expected.len();
    for postimage in expected {
        let key = postimage.key;
        let observed = match postimage.timers {
            Some((age, delay)) => executor
                .entities()
                .get(key)
                .is_some_and(|drop| drop.age_ticks == age && drop.pickup_delay_ticks == delay),
            None => !executor.entities().is_alive(key),
        };
        // An Applied receipt consumes real owner work, not a per-op receipt.
        // Verify the exact postimages before counting each changed drop.
        if observed && applied.footprint().contains_entity(key.id) {
            if postimage.timers.is_none() {
                report.expired += 1;
            } else {
                report.timer_updates += 1;
            }
        } else {
            tracing::error!(?key, "applied drop timer postimage mismatch");
            valid = false;
        }
    }
    if valid {
        Ok(())
    } else {
        Err(DropTickInterruption::InvalidCommittedTimer)
    }
}

fn apply_drop_timers<H: PreEventHook + PostEventHook>(
    executor: &mut CommitExecutor<'_>,
    keys: &[EntityKey],
    hooks: &mut H,
    report: &mut DropTickReport,
) -> Result<(), DropTickInterruption> {
    for keys in keys.chunks(TIMER_BATCH_KEYS) {
        let Some(TimerBatch { plan, expected }) = plan_timer_batch(executor, keys, report)? else {
            continue;
        };
        match FlowRunner::run(executor, Ok(plan), hooks) {
            FlowOutcome::Applied(applied) => {
                account_timer_postimages(executor, applied, &expected, report)?
            }
            FlowOutcome::Rejected(reject) if local_drop_rejection(&reject) => {
                if let [only] = expected.as_slice() {
                    report.isolate_rejected_drop(only.key, reject);
                    continue;
                }
                // Only a known non-applied rejection reaches this branch.
                // Reread each original candidate from the live owner; never
                // replay a previously Applied/Indeterminate transaction.
                tracing::debug!(
                    members = expected.len(),
                    ?reject,
                    "drop timer batch rejected; isolate individual plans"
                );
                for candidate in expected {
                    let Some(TimerBatch { plan, expected }) =
                        plan_timer_batch(executor, std::slice::from_ref(&candidate.key), report)?
                    else {
                        continue;
                    };
                    match FlowRunner::run(executor, Ok(plan), hooks) {
                        FlowOutcome::Applied(applied) => {
                            account_timer_postimages(executor, applied, &expected, report)?
                        }
                        FlowOutcome::Rejected(reject) if local_drop_rejection(&reject) => {
                            report.isolate_rejected_drop(candidate.key, reject);
                        }
                        outcome => return Err(DropTickInterruption::Flow(Box::new(outcome))),
                    }
                }
            }
            outcome => return Err(DropTickInterruption::Flow(Box::new(outcome))),
        }
    }
    Ok(())
}

fn merge_live_drops<H: PreEventHook + PostEventHook>(
    executor: &mut CommitExecutor<'_>,
    keys: &[EntityKey],
    official: &OfficialData,
    hooks: &mut H,
    report: &mut DropTickReport,
) -> Result<(), DropTickInterruption> {
    for key in keys {
        if report.is_isolated(*key) {
            continue;
        }
        let Some(drop) = executor.entities().get(*key) else {
            continue;
        };
        let Some(snapshot) = drop.snapshot() else {
            continue;
        }; // infinite age never merges
        let candidates = merge_candidates(executor.world().spatial(), &snapshot)
            .map_err(DropTickInterruption::Spatial)?;
        for other in candidates {
            if report.is_isolated(other) {
                continue;
            }
            // Every pair is reread from the unique owner after earlier
            // same-tick merges; no plan or postimage survives another commit.
            let Some(first) = executor.entities().get(*key) else {
                break;
            };
            let Some(second) = executor.entities().get(other) else {
                continue;
            };
            if !first.stack.can_stack_with(&second.stack)
                || first.pickup_owner != second.pickup_owner
            {
                continue;
            }
            let limit = match effective_max_stack(&first.stack, official) {
                Ok(limit) => limit,
                Err(error) => {
                    report.isolate_invalid_drop(*key, error);
                    break;
                }
            };
            let Some(plan) =
                plan_owner_merge(first, second, limit).map_err(DropTickInterruption::Plan)?
            else {
                continue;
            };
            // Rev 5 §9.1.1: classify item conversion failures at the entity
            // boundary. The survivor's failure ends only its candidate loop;
            // a donor's failure skips only that donor, not another valid pair.
            if let Err(error) = game_to_wire_stack(Some(&first.stack), official) {
                report.isolate_invalid_drop(*key, error);
                break;
            }
            if let Err(error) = game_to_wire_stack(Some(&second.stack), official) {
                report.isolate_invalid_drop(other, error);
                continue;
            }
            match FlowRunner::run(executor, Ok(plan), hooks) {
                FlowOutcome::Applied(_) => report.merges += 1,
                outcome => return Err(DropTickInterruption::Flow(Box::new(outcome))),
            }
        }
    }
    Ok(())
}

fn publish_committed_pickup(
    view: FlowReadView<'_>,
    pos: Vec3d,
    packet: &TakeItemEntityS2C,
    read: &impl RecipientRead,
    sink: &mut impl PublishSink,
    faults: &mut Vec<(Recipient, PublishError)>,
) -> Result<PublishReport, PublishError> {
    let query = view
        .world
        .spatial()
        .query_radius(pos, VISIBILITY_RADIUS)
        .map_err(|error| PublishError::Spatial(format!("{error:?}")))?;
    let stats = SpatialPublishStats {
        visited_buckets: query.visited_buckets,
        examined_entries: query.examined_entries,
        matched_entries: query.entries.len(),
    };
    let mut recipients = Vec::new();
    let mut unavailable = Vec::new();
    for entry in query.entries {
        let SpatialId::Player(id) = entry.id else {
            continue;
        };
        let Some(player) = view.players.get(id) else {
            return Err(PublishError::InvalidInput(
                "spatial player missing from owner",
            ));
        };
        match read.recipient(id) {
            Some(recipient) if recipient.player != id => {
                return Err(PublishError::InvalidInput(
                    "recipient owner returned a different player",
                ));
            }
            Some(recipient)
                if recipient.protocol_state == ProtocolState::Play
                    && recipient.conn_gen == player.conn_gen() =>
            {
                recipients.push(recipient)
            }
            _ => unavailable.push(id),
        }
    }
    let mut report = match publish_pickup_animation(sink, &recipients, packet) {
        Ok(report) => report,
        Err(PublishError::Protocol(
            ProtocolError::Compression(_) | ProtocolError::FrameTooLarge { .. },
        )) => {
            // Grouped encoding fails before any frame is enqueued. Retry
            // those same valid recipients individually only on actual
            // framing failure, preserving successful peer publications.
            let mut report = PublishReport::default();
            for recipient in recipients {
                match publish_pickup_animation(sink, &[recipient], packet) {
                    Ok(mut part) => {
                        report.queued_frames += part.queued_frames;
                        report.dropped_visual_frames += part.dropped_visual_frames;
                        report.pending.append(&mut part.pending);
                    }
                    Err(
                        error @ PublishError::Protocol(
                            ProtocolError::Compression(_) | ProtocolError::FrameTooLarge { .. },
                        ),
                    ) => faults.push((recipient, error)),
                    Err(error) => return Err(error),
                }
            }
            report
        }
        Err(error) => return Err(error),
    };
    report.unavailable = unavailable;
    report.spatial = Some(stats);
    Ok(report)
}

fn contact_live_players<H: PreEventHook + PostEventHook>(
    executor: &mut CommitExecutor<'_>,
    official: &OfficialData,
    hooks: &mut H,
    read: &impl RecipientRead,
    sink: &mut impl PublishSink,
    report: &mut DropTickReport,
) -> Result<(), DropTickInterruption> {
    if executor.entities().is_empty() {
        return Ok(());
    }
    let players: Vec<_> = executor.players().iter().map(|(id, _)| id).collect();
    for player in players {
        let Some(record) = executor.players().get(player) else {
            continue;
        };
        if record.mode() == GameMode::Spectator {
            continue;
        }
        let candidates = pickup_candidates(executor.world().spatial(), record.world_aabb())
            .map_err(DropTickInterruption::Spatial)?;
        for key in candidates {
            if report.is_isolated(key) {
                continue;
            }
            let Some(record) = executor.players().get(player) else {
                break;
            };
            let Some(drop) = executor.entities().get(key) else {
                continue;
            };
            // Do not even ask the item/inventory planner about a forbidden
            // owner or non-contacted, still-delayed or expired drop.
            if drop.pickup_owner.is_some_and(|owner| owner != player)
                || drop.pickup_delay_ticks != 0
                || drop.age_ticks >= 6000
                || !pickup_contact(record.world_aabb(), drop.pos)
            {
                continue;
            }
            let max_stack = match effective_max_stack(&drop.stack, official) {
                Ok(limit) => limit,
                Err(error) => {
                    report.isolate_invalid_drop(key, error);
                    continue;
                }
            };
            if let Err(error) = game_to_wire_stack(Some(&drop.stack), official) {
                report.isolate_invalid_drop(key, error);
                continue;
            }
            let before = drop.stack.clone();
            let pos = drop.pos;
            let item_id = i32::try_from(key.id.0)
                .map_err(|_| DropTickInterruption::InvalidCommittedPickup)?;
            let player_id = i32::try_from(record.entity_id().0)
                .map_err(|_| DropTickInterruption::InvalidCommittedPickup)?;
            let planned = match plan_contact_pickup(
                player,
                record,
                drop,
                max_stack,
                ResyncHint::PlayerInventory(player),
            ) {
                Ok(Some(plan)) => Ok(plan),
                // Full inventory returns None from either planner; no
                // FlowRunner invocation means no rejection-resync traffic.
                Ok(None) => continue,
                Err(reject) => Err(reject),
            };
            match FlowRunner::run(executor, planned, hooks) {
                FlowOutcome::Applied(_) => {
                    let remaining = match executor.entities().get(key) {
                        Some(after)
                            if after.stack.item == before.item
                                && after.stack.components == before.components =>
                        {
                            after.stack.count
                        }
                        Some(_) => return Err(DropTickInterruption::InvalidCommittedPickup),
                        None => 0,
                    };
                    let amount = before
                        .count
                        .checked_sub(remaining)
                        .filter(|count| *count > 0)
                        .ok_or(DropTickInterruption::InvalidCommittedPickup)?;
                    report.pickups += 1;
                    report.items_picked_up += u64::from(amount);
                    // The only visual packet is emitted from the real Applied
                    // owner postimage. Generic receipt dispatch remains the
                    // sole owner of inventory/drop metadata/critical removal.
                    let packet = TakeItemEntityS2C {
                        item_id,
                        player_id,
                        amount: i32::from(amount),
                    };
                    report.pickup_publications.push(publish_committed_pickup(
                        executor.read(),
                        pos,
                        &packet,
                        read,
                        sink,
                        &mut report.pickup_recipient_faults,
                    ));
                }
                FlowOutcome::Rejected(reject) => report.rejected_pickups.push(reject),
                outcome => return Err(DropTickInterruption::Flow(Box::new(outcome))),
            }
        }
    }
    Ok(())
}

/// Synchronous single-owner DropTickAndMerge. Advance timers, commit fresh
/// gravity/collision postimages, then merge and contact using the live owner.
/// The generic critical receipt dispatcher owns motion and other entity
/// publication. No motion plan is retained across another commit or tick.
pub fn run_drop_tick<H: PreEventHook + PostEventHook>(
    executor: &mut CommitExecutor<'_>,
    official: &OfficialData,
    hooks: &mut H,
    read: &impl RecipientRead,
    sink: &mut impl PublishSink,
) -> DropTickReport {
    if executor.entities().is_empty() {
        return DropTickReport::default();
    }
    let mut report = DropTickReport::default();
    let keys: Vec<_> = executor.entities().iter().map(|drop| drop.key).collect();
    report.interrupted = apply_drop_timers(executor, &keys, hooks, &mut report)
        .and_then(|()| {
            super::motion::apply_drop_motion(executor, &keys, official, hooks, &mut report)
        })
        .and_then(|()| merge_live_drops(executor, &keys, official, hooks, &mut report))
        .and_then(|()| contact_live_players(executor, official, hooks, read, sink, &mut report))
        .err();
    report
}
