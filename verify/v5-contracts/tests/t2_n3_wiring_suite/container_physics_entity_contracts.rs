//! Independent N3-3 pure proposal and staged-owner contracts. These cases
//! assert actual public planner results and never mint a synthetic receipt.

use std::{collections::BTreeSet, path::Path};

use arrow_engine::official::OfficialData;
use arrow_game::{
    container::{
        ChestSlot, ChestView, ContainerItemRead, ContainerPlanError, ContainerSlots,
        ContainerTarget, ContainerTransferPlan, ContainerView, FurnaceClickSlot, FurnaceFuel,
        FurnaceRecipe, FurnaceRuleResolver, FurnaceTickDelta, FurnaceTickState, HopperEndpoint,
        HopperFace, SlotWrite, plan_chest_shift_click, plan_chest_slot_click,
        plan_furnace_slot_click, plan_furnace_tick, plan_hopper_pull, plan_hopper_push,
    },
    drops::physics::{DropCollisionRead, DropPhysicsError, DropPhysicsInput, step_drop_physics},
    item::{ItemComponents, ItemStack, slot_box::SlotBox},
    types::{BlockPos, ItemRead, Vec3d},
};

fn load_official() -> OfficialData {
    OfficialData::load_from_env_or_root(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .expect("real pinned MC 26.3 data required")
}

// Thin read-only adapter on actual SlotBox, not a second inventory authority.
struct Slots(SlotBox);
impl Slots {
    fn new(size: usize) -> Self {
        Self(SlotBox::new(size).unwrap())
    }
    fn set(&mut self, index: usize, stack: ItemStack) {
        self.0.set_slot(index, Some(stack)).unwrap();
    }
    fn snapshot(&self) -> (Vec<Option<ItemStack>>, u64) {
        (self.0.snapshot_slots(), self.0.revision())
    }
    fn view(&self, target: ContainerTarget) -> ContainerView<'_> {
        ContainerView::new(target, self)
    }
}
impl ContainerSlots for Slots {
    fn capacity(&self) -> usize {
        self.0.capacity()
    }
    fn revision(&self) -> u64 {
        self.0.revision()
    }
    fn slot(&self, index: usize) -> Option<&ItemStack> {
        self.0.slot(index)
    }
}

// Narrow, real pinned factual resolver for this independent raw-iron/coal
// fixture only. OfficialData verifies the 26.3 JAR and component reports.
// Read-only author audit of nested JAR a362163e...:
// recipe/iron_ingot_from_smelting_raw_iron.json SHA 8ad85fd9...f52d:
// raw_iron -> iron_ingot, count default 1, cookingtime 200.
// cooking/time_coal.json SHA f7bce61c...fe97: 1600 / normal factor 1;
// cooking/speed_default.json SHA f588d7ef...ba9e: normal multiplier 1.0.
// All 73 actual smelting recipe ingredients inspected; dirt not literal or
// in the three selector tags. Unsupported facts return Err, never fake match.
struct PinnedRules(OfficialData);
impl PinnedRules {
    fn new() -> Self {
        let data = load_official();
        let dirt = data.item_by_name("minecraft:dirt").unwrap();
        for tag in [
            "minecraft:logs_that_burn",
            "minecraft:smelts_to_glass",
            "minecraft:leaves",
        ] {
            assert_eq!(data.item_tag_contains(tag, dirt), Some(false));
        }
        Self(data)
    }
    fn stack(&self, name: &str, count: u16) -> ItemStack {
        ItemStack::new(
            self.0.item_by_name(name).expect("real registry item"),
            count,
        )
    }
}
impl ContainerItemRead for PinnedRules {
    fn max_stack(&self, stack: &ItemStack) -> Option<u16> {
        if stack.components != ItemComponents::default() {
            return None;
        }
        self.0.max_stack_size(stack.item)
    }
}
impl FurnaceRuleResolver for PinnedRules {
    fn smelting_recipe(
        &self,
        input: &ItemStack,
    ) -> Result<Option<FurnaceRecipe>, ContainerPlanError> {
        if input.components != ItemComponents::default() {
            return Err(ContainerPlanError::InvalidFurnaceRule);
        }
        match self.0.item_name(input.item) {
            Some("minecraft:raw_iron") => Ok(Some(FurnaceRecipe {
                result: self.stack("minecraft:iron_ingot", 1),
                cook_ticks: 200,
            })),
            Some("minecraft:dirt") => Ok(None),
            _ => Err(ContainerPlanError::InvalidFurnaceRule),
        }
    }
    fn fuel(&self, stack: &ItemStack) -> Result<Option<FurnaceFuel>, ContainerPlanError> {
        if stack.components != ItemComponents::default() {
            return Err(ContainerPlanError::InvalidFurnaceRule);
        }
        let components = self
            .0
            .item_components(stack.item)
            .ok_or(ContainerPlanError::InvalidFurnaceRule)?;
        let Some(fuel) = components.get("minecraft:cooking_fuel") else {
            return Ok(None);
        };
        if self.0.item_name(stack.item) != Some("minecraft:coal")
            || fuel["burn_time"].as_str() != Some("minecraft:cooking/time_coal")
            || fuel["speed_multiplier"].as_str() != Some("minecraft:cooking/speed_default")
            || components.contains_key("minecraft:use_remainder")
        {
            return Err(ContainerPlanError::InvalidFurnaceRule);
        }
        Ok(Some(FurnaceFuel {
            burn_ticks: 1600,
            speed_multiplier: 1.0,
            remainder: None,
        }))
    }
    fn smelt_fuel_replacement(
        &self,
        input: &ItemStack,
        _: Option<&ItemStack>,
    ) -> Result<Option<ItemStack>, ContainerPlanError> {
        if self.0.item_name(input.item) == Some("minecraft:raw_iron") {
            Ok(None)
        } else {
            Err(ContainerPlanError::UnsupportedFurnaceEffect)
        }
    }
}

const PLAYER: ContainerTarget = ContainerTarget::PlayerMain;
const A: ContainerTarget = ContainerTarget::Container(BlockPos::new(0, 64, 0));
const B: ContainerTarget = ContainerTarget::Container(BlockPos::new(1, 64, 0));

fn write(target: ContainerTarget, slot_index: usize, new_stack: Option<ItemStack>) -> SlotWrite {
    SlotWrite {
        container_id: target,
        slot_index,
        new_stack,
    }
}

fn assert_plan(
    plan: ContainerTransferPlan,
    revisions: &[(ContainerTarget, u64)],
    writes: &[SlotWrite],
) {
    assert_eq!(plan.expected_revisions, revisions);
    assert_eq!(plan.writes, writes);
}

#[test]
fn t1_chest_single_double_transfer_proposals_and_rejection() {
    let rules = PinnedRules::new();
    let stone = |count| rules.stack("minecraft:stone", count);
    let dirt = |count| rules.stack("minecraft:dirt", count);
    let mut player = Slots::new(41);
    player.set(0, stone(10));
    player.set(8, stone(63));
    let mut primary = Slots::new(27);
    primary.set(1, stone(60));
    {
        let chest = ChestView::single(primary.view(A)).unwrap();
        assert_eq!(chest.capacity(), 27);
        let before = (player.snapshot(), primary.snapshot());
        let plan =
            plan_chest_shift_click(&chest, player.view(PLAYER), ChestSlot::Player(0), &rules)
                .unwrap();
        assert_plan(
            plan,
            &[(PLAYER, player.revision()), (A, primary.revision())],
            &[
                write(A, 1, Some(stone(64))),
                write(A, 0, Some(stone(6))),
                write(PLAYER, 0, None),
            ],
        );
        assert_eq!((player.snapshot(), primary.snapshot()), before);
    }

    for index in 0..26 {
        primary.set(index, dirt(64));
    }
    primary.set(26, stone(63));
    let mut secondary = Slots::new(27);
    secondary.set(0, stone(62));
    let chest = ChestView::double(primary.view(A), secondary.view(B)).unwrap();
    assert_eq!(chest.capacity(), 54);
    assert!(matches!(
        ChestView::double(primary.view(A), secondary.view(A)),
        Err(ContainerPlanError::InvalidPair)
    ));
    let before = (player.snapshot(), primary.snapshot(), secondary.snapshot());
    let revisions = [
        (PLAYER, player.revision()),
        (A, primary.revision()),
        (B, secondary.revision()),
    ];
    let shift =
        plan_chest_shift_click(&chest, player.view(PLAYER), ChestSlot::Player(0), &rules).unwrap();
    assert_plan(
        shift,
        &revisions,
        &[
            write(A, 26, Some(stone(64))),
            write(B, 0, Some(stone(64))),
            write(B, 1, Some(stone(7))),
            write(PLAYER, 0, None),
        ],
    );

    // Canonical secondary logical slot 27; reverse menu order merges hotbar
    // 8 then 0 before occupying empty hotbar 7, excluding non-storage slots.
    let reverse =
        plan_chest_shift_click(&chest, player.view(PLAYER), ChestSlot::Chest(27), &rules).unwrap();
    assert_plan(
        reverse,
        &revisions,
        &[
            write(PLAYER, 8, Some(stone(64))),
            write(PLAYER, 0, Some(stone(64))),
            write(PLAYER, 7, Some(stone(7))),
            write(B, 0, None),
        ],
    );
    let click = plan_chest_slot_click(
        &chest,
        player.view(PLAYER),
        ChestSlot::Chest(27),
        ChestSlot::Player(8),
        5,
        &rules,
    )
    .unwrap();
    assert_plan(
        click,
        &revisions,
        &[
            write(PLAYER, 8, Some(stone(64))),
            write(B, 0, Some(stone(61))),
        ],
    );
    let incompatible = plan_chest_slot_click(
        &chest,
        player.view(PLAYER),
        ChestSlot::Player(0),
        ChestSlot::Chest(0),
        5,
        &rules,
    )
    .unwrap();
    assert_plan(incompatible, &revisions, &[]);
    assert!(matches!(
        plan_chest_slot_click(
            &chest,
            player.view(PLAYER),
            ChestSlot::Player(0),
            ChestSlot::Chest(54),
            1,
            &rules
        ),
        Err(ContainerPlanError::SlotOutOfBounds { .. })
    ));
    assert!(matches!(
        plan_chest_shift_click(&chest, player.view(PLAYER), ChestSlot::Player(36), &rules),
        Err(ContainerPlanError::SlotOutOfBounds { .. })
    ));
    assert_eq!(
        plan_chest_slot_click(
            &chest,
            player.view(PLAYER),
            ChestSlot::Player(0),
            ChestSlot::Chest(0),
            0,
            &rules
        ),
        Err(ContainerPlanError::InvalidCount)
    );
    assert_eq!(
        (player.snapshot(), primary.snapshot(), secondary.snapshot()),
        before
    );
}

#[test]
fn t1_hopper_one_item_furnace_faces_and_cooldown() {
    let rules = PinnedRules::new();
    let raw = |count| rules.stack("minecraft:raw_iron", count);
    let coal = |count| rules.stack("minecraft:coal", count);
    let iron = |count| rules.stack("minecraft:iron_ingot", count);
    let mut hopper = Slots::new(5);
    hopper.set(0, raw(2));
    hopper.set(1, coal(3));
    hopper.set(2, iron(63));
    let mut furnace = Slots::new(3);
    furnace.set(0, raw(2));
    furnace.set(1, coal(63));
    furnace.set(2, iron(4));
    let before = (hopper.snapshot(), furnace.snapshot());
    let endpoint = |face| HopperEndpoint::Furnace {
        view: furnace.view(B),
        face,
    };
    let revs = [(B, furnace.revision()), (A, hopper.revision())];
    let top = plan_hopper_push(hopper.view(A), endpoint(HopperFace::Top), true, 0, &rules).unwrap();
    assert_eq!(top.new_cooldown_ticks, 8);
    assert_plan(
        top.transfer,
        &revs,
        &[write(B, 0, Some(raw(3))), write(A, 0, Some(raw(1)))],
    );
    let side =
        plan_hopper_push(hopper.view(A), endpoint(HopperFace::Side), true, 0, &rules).unwrap();
    assert_eq!(side.new_cooldown_ticks, 8);
    assert_plan(
        side.transfer,
        &revs,
        &[write(B, 1, Some(coal(64))), write(A, 1, Some(coal(2)))],
    );
    let bottom = plan_hopper_push(
        hopper.view(A),
        endpoint(HopperFace::Bottom),
        true,
        0,
        &rules,
    )
    .unwrap();
    assert_eq!(bottom.new_cooldown_ticks, 0);
    assert_plan(bottom.transfer, &revs, &[]);
    let pull = plan_hopper_pull(
        hopper.view(A),
        endpoint(HopperFace::Bottom),
        true,
        0,
        &rules,
    )
    .unwrap();
    assert_eq!(pull.new_cooldown_ticks, 8);
    assert_plan(
        pull.transfer,
        &revs,
        &[write(A, 2, Some(iron(64))), write(B, 2, Some(iron(3)))],
    );
    for face in [HopperFace::Top, HopperFace::Side] {
        let rejected = plan_hopper_pull(hopper.view(A), endpoint(face), true, 0, &rules).unwrap();
        assert_eq!(rejected.new_cooldown_ticks, 0);
        assert_plan(rejected.transfer, &revs, &[]);
    }
    for (enabled, remaining) in [(false, 0), (true, 3)] {
        let gated = plan_hopper_push(
            hopper.view(A),
            endpoint(HopperFace::Top),
            enabled,
            remaining,
            &rules,
        )
        .unwrap();
        assert_eq!(gated.new_cooldown_ticks, remaining);
        assert_plan(gated.transfer, &revs, &[]);
    }
    assert_eq!((hopper.snapshot(), furnace.snapshot()), before);
}

#[test]
fn t1_furnace_real_recipe_fuel_progress_output_and_rejection() {
    let rules = PinnedRules::new();
    let raw = |count| rules.stack("minecraft:raw_iron", count);
    let coal = |count| rules.stack("minecraft:coal", count);
    let iron = |count| rules.stack("minecraft:iron_ingot", count);
    let mut furnace = Slots::new(3);
    furnace.set(0, raw(2));
    furnace.set(1, coal(2));
    furnace.set(2, iron(63));
    let cold = FurnaceTickState {
        timers: FurnaceTickDelta::default(),
        cook_total: 200,
        speed_multiplier: 1.0,
    };
    let before = furnace.snapshot();
    let ignition = plan_furnace_tick(furnace.view(A), cold, &rules).unwrap();
    assert_eq!(
        ignition.delta,
        FurnaceTickDelta {
            burn_ticks_left: 1600,
            cook_progress: 1,
            fuel_total: 1600
        }
    );
    assert_plan(
        ignition.transfer,
        &[(A, furnace.revision())],
        &[write(A, 1, Some(coal(1)))],
    );
    assert_eq!(furnace.snapshot(), before);

    // Separate explicit owner preimage for the final tick, not a simulated
    // commit of the prior proposal. Both input and output remain real slots.
    furnace.set(1, coal(1));
    let hot = FurnaceTickState {
        timers: FurnaceTickDelta {
            burn_ticks_left: 1600,
            cook_progress: 199,
            fuel_total: 1600,
        },
        cook_total: 200,
        speed_multiplier: 1.0,
    };
    let before = furnace.snapshot();
    let done = plan_furnace_tick(furnace.view(A), hot, &rules).unwrap();
    assert_eq!(
        done.delta,
        FurnaceTickDelta {
            burn_ticks_left: 1599,
            cook_progress: 0,
            fuel_total: 1600
        }
    );
    assert_plan(
        done.transfer,
        &[(A, furnace.revision())],
        &[write(A, 0, Some(raw(1))), write(A, 2, Some(iron(64)))],
    );
    assert_eq!(furnace.snapshot(), before);

    furnace.set(2, iron(64));
    let before = furnace.snapshot();
    let blocked = plan_furnace_tick(furnace.view(A), cold, &rules).unwrap();
    assert_eq!(blocked.delta, cold.timers);
    assert_plan(blocked.transfer, &[(A, furnace.revision())], &[]);
    assert_eq!(furnace.snapshot(), before);
    furnace.set(2, iron(63));
    furnace.set(0, rules.stack("minecraft:dirt", 2));
    let before = furnace.snapshot();
    let invalid = plan_furnace_tick(furnace.view(A), cold, &rules).unwrap();
    assert_eq!(invalid.delta, cold.timers);
    assert_plan(invalid.transfer, &[(A, furnace.revision())], &[]);
    let mut player = Slots::new(41);
    player.set(0, iron(2));
    let player_before = player.snapshot();
    assert_eq!(
        plan_furnace_slot_click(
            furnace.view(A),
            player.view(PLAYER),
            FurnaceClickSlot::Player(0),
            FurnaceClickSlot::Furnace(2),
            1,
            &rules
        ),
        Err(ContainerPlanError::InvalidPlacement)
    );
    assert_eq!(furnace.snapshot(), before);
    assert_eq!(player.snapshot(), player_before);
}

// Exact small solid-voxel read fixture for the pure collision trait: every
// unspecified cell within the bounded region is air; outside/holes unavailable.
struct Voxels {
    solids: BTreeSet<BlockPos>,
    holes: BTreeSet<BlockPos>,
    friction: f64,
}
impl Voxels {
    fn new(solids: impl IntoIterator<Item = BlockPos>) -> Self {
        Self {
            solids: solids.into_iter().collect(),
            holes: BTreeSet::new(),
            friction: 0.6,
        }
    }
}
impl DropCollisionRead for Voxels {
    fn is_solid(&self, pos: BlockPos) -> Option<bool> {
        if !(-10..=10).contains(&pos.x)
            || !(-10..=10).contains(&pos.y)
            || !(-10..=10).contains(&pos.z)
            || self.holes.contains(&pos)
        {
            return None;
        }
        Some(self.solids.contains(&pos))
    }
    fn block_slipperiness(&self, pos: BlockPos) -> Option<f64> {
        self.is_solid(pos)?.then_some(self.friction)
    }
}
fn motion(pos: Vec3d, velocity: Vec3d, has_gravity: bool) -> DropPhysicsInput {
    DropPhysicsInput {
        pos,
        velocity,
        on_ground: false,
        has_gravity,
    }
}

#[test]
fn t1_drop_physics_exact_gravity_drag_ground_friction_and_yxz() {
    let air = Voxels::new([]);
    let start = motion(Vec3d::new(0.5, 2.5, 0.5), Vec3d::new(0.2, 0.1, -0.3), true);
    let step = step_drop_physics(&start, &air).unwrap();
    assert_eq!(
        step.pos,
        Vec3d::new(0.5 + 0.2, 2.5 + (0.1 - 0.04), 0.5 - 0.3)
    );
    assert_eq!(
        step.velocity,
        Vec3d::new(0.2 * 0.98, (0.1 - 0.04) * 0.98, -0.3 * 0.98)
    );
    assert!(!step.on_ground);
    assert!(step.moved);

    let floor = Voxels::new([BlockPos::new(0, 0, 0), BlockPos::new(1, 0, 0)]);
    let falling = motion(
        Vec3d::new(0.5, 1.25, 0.5),
        Vec3d::new(0.5, -1.0, 0.25),
        true,
    );
    let landed = step_drop_physics(&falling, &floor).unwrap();
    assert_eq!(landed.pos, Vec3d::new(1.0, 1.0, 0.75));
    assert_eq!(
        landed.velocity,
        Vec3d::new(0.5 * (0.6 * 0.98), 0.0, 0.25 * (0.6 * 0.98))
    );
    assert!(landed.on_ground);
    assert!(landed.moved);

    // Y must reach height 1 before X tests the wall; X must clip before Z
    // escapes that wall's z-plane. An X-first or Z-before-X sweep differs.
    let wall = Voxels::new([BlockPos::new(1, 1, 0)]);
    let diagonal = motion(Vec3d::new(0.5, 2.5, 0.5), Vec3d::new(1.0, -1.5, 1.0), false);
    let clipped = step_drop_physics(&diagonal, &wall).unwrap();
    assert_eq!(clipped.pos, Vec3d::new(0.875, 1.0, 1.5));
    assert_eq!(clipped.velocity, Vec3d::new(0.0, -1.5 * 0.98, 0.98));
    assert!(!clipped.on_ground);
    assert!(clipped.moved);
}

#[test]
fn t1_drop_physics_half_open_nearest_sweep_unloaded_overlap_and_bounds() {
    let mut world = Voxels::new([BlockPos::new(1, 2, 0)]);
    world.holes.insert(BlockPos::new(2, 2, 0));
    let fast = motion(Vec3d::new(0.5, 2.5, 0.5), Vec3d::new(5.0, 0.0, 0.0), false);
    let near = step_drop_physics(&fast, &world).unwrap();
    assert_eq!(near.pos, Vec3d::new(0.875, 2.5, 0.5));
    assert_eq!(near.velocity.x, 0.0);
    // A face exactly at x=1 is outside the x=1 cell while stationary.
    world.solids.clear();
    world.holes.insert(BlockPos::new(1, 2, 0));
    let touching = motion(
        Vec3d::new(0.875, 2.5, 0.5),
        Vec3d::new(0.0, 0.0, 0.0),
        false,
    );
    assert!(!step_drop_physics(&touching, &world).unwrap().moved);
    assert_eq!(
        step_drop_physics(&fast, &world),
        Err(DropPhysicsError::UnloadedChunk)
    );
    // Full orthogonal footprint includes both z=0 and z=1. Even a solid
    // in the first touched cell does not hide unavailable data in its plane.
    let mut plane = Voxels::new([BlockPos::new(1, 2, 0)]);
    plane.holes.insert(BlockPos::new(1, 2, 1));
    let straddle = motion(Vec3d::new(0.5, 2.5, 1.0), Vec3d::new(1.0, 0.0, 0.0), false);
    assert_eq!(
        step_drop_physics(&straddle, &plane),
        Err(DropPhysicsError::UnloadedChunk)
    );

    let overlap = Voxels::new([BlockPos::new(0, 2, 0)]);
    let pos = Vec3d::new(0.875, 2.5, 0.5);
    let deeper = motion(pos, Vec3d::new(-0.25, 0.0, 0.0), false);
    let stopped = step_drop_physics(&deeper, &overlap).unwrap();
    assert_eq!(stopped.pos, pos);
    assert_eq!(stopped.velocity.x, 0.0);
    let exit = motion(pos, Vec3d::new(0.5, 0.0, 0.0), false);
    let exited = step_drop_physics(&exit, &overlap).unwrap();
    assert_eq!(exited.pos, Vec3d::new(1.375, 2.5, 0.5));
    assert_eq!(exited.velocity.x, 0.5 * 0.98);

    let air = Voxels::new([]);
    let zero = Vec3d::new(0.0, 0.0, 0.0);
    for input in [
        motion(Vec3d::new(f64::NAN, 0.0, 0.0), zero, false),
        motion(
            Vec3d::new(0.5, 2.5, 0.5),
            Vec3d::new(0.0, f64::INFINITY, 0.0),
            false,
        ),
    ] {
        assert_eq!(
            step_drop_physics(&input, &air),
            Err(DropPhysicsError::NonFiniteState)
        );
    }
    for input in [
        motion(Vec3d::new(30_000_001.0, 0.0, 0.0), zero, false),
        motion(Vec3d::new(0.0, 0.0, -30_000_001.0), zero, false),
        motion(Vec3d::new(0.0, 20_000_001.0, 0.0), zero, false),
        motion(
            Vec3d::new(30_000_000.0, 0.0, 0.0),
            Vec3d::new(1.0, 0.0, 0.0),
            false,
        ),
        motion(
            Vec3d::new(0.5, 2.5, 0.5),
            Vec3d::new(4097.0, 0.0, 0.0),
            false,
        ),
    ] {
        assert_eq!(
            step_drop_physics(&input, &air),
            Err(DropPhysicsError::OutOfBounds)
        );
    }
    let mut invalid_floor = Voxels::new([BlockPos::new(0, 0, 0)]);
    let resting = motion(Vec3d::new(0.5, 1.0, 0.5), zero, true);
    for invalid in [0.0, 1.1, f64::NAN] {
        invalid_floor.friction = invalid;
        assert_eq!(
            step_drop_physics(&resting, &invalid_floor),
            Err(DropPhysicsError::InvalidSlipperiness)
        );
    }
}

#[test]
fn t2_entity_stage_cross_kind_reuse_spatial_proposals_and_rollback() {
    use arrow_engine::{
        flow::{
            CommitExecutor, FlowOutcome, FlowReadView, FlowRunner, PostCommitDispatcher,
            PostEventDelivery, PostEventHook, PreEventHook,
        },
        persist::PERSIST_SCHEMA_VERSION,
        state::{
            entity::{
                DropSaveRecord, EntityRecord, EntityStore, LivingSaveRecord, PersistedDrop,
                ProjectileSaveRecord,
            },
            player::PlayerStore,
            shared::{SharedStore, StoreError},
            world::{Chunk, SpatialChange, SpatialId, WorldState},
        },
    };
    use arrow_game::{
        change::{
            MutationCause, PlannedTx, PlannedTxBuilder, PostEventSpec, PreEventDecision,
            PreEventSpec, Precondition, StateOp,
        },
        types::{BlockStateId, ChunkPos, EntityGen, EntityId, EntityKey, Rotation, SaveGen},
    };
    use uuid::Uuid;

    // Actual production drop-only commit path; these plans declare no events.
    // No callback pretends to grant or complete a transaction.
    struct NoDeclaredEvents;
    impl PreEventHook for NoDeclaredEvents {
        fn pre_event(
            &mut self,
            _: &PreEventSpec,
            _: Option<&PlannedTx>,
            _: FlowReadView<'_>,
        ) -> PreEventDecision {
            panic!("unexpected declared pre-event for drop retirement")
        }
    }
    impl PostEventHook for NoDeclaredEvents {
        fn post_event(&mut self, _: &PostEventSpec, _: FlowReadView<'_>) -> PostEventDelivery {
            panic!("unexpected declared post-event for drop retirement")
        }
    }

    let official = load_official();
    let stone = ItemStack::new(official.item_by_name("minecraft:stone").unwrap(), 2);
    let pig = official
        .entity_by_name("minecraft:pig")
        .expect("actual registered living type");
    let arrow = official
        .entity_by_name("minecraft:arrow")
        .expect("actual registered projectile type");
    let first = EntityKey {
        id: EntityId(10),
        r#gen: EntityGen(7),
    };
    let ceiling = EntityKey {
        id: EntityId(20),
        r#gen: EntityGen(u32::MAX),
    };
    let kept = EntityKey {
        id: EntityId(30),
        r#gen: EntityGen(2),
    };
    let pos = Vec3d::new(1.5, 64.0, 1.5);
    let zero = Vec3d::new(0.0, 0.0, 0.0);
    let rotation = Rotation {
        yaw: 0.0,
        pitch: 0.0,
    };
    let mut world = WorldState::new(1);
    world
        .insert_chunk(ChunkPos::new(0, 0), Chunk::filled(BlockStateId::AIR))
        .unwrap();
    let mut entities = EntityStore::new(EntityId(1));
    assert!(entities.is_empty());
    assert_eq!(entities.record_count(), 0);

    // Genuine public startup restore creates the existing drop preimages,
    // including a maximum generation, in the actual owner and spatial index.
    let save = DropSaveRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        save_gen: SaveGen(1),
        drops: [first, ceiling, kept]
            .into_iter()
            .map(|entity| PersistedDrop {
                entity,
                pos,
                velocity: zero,
                item: stone.clone(),
                age_ticks: 0,
                pickup_delay_ticks: 0,
                pickup_owner: None,
                infinite_age: false,
            })
            .collect(),
    };
    entities
        .restore_drops_from_record(&save)
        .unwrap()
        .install(world.spatial_mut())
        .unwrap();
    assert_eq!(entities.len(), 3);
    assert_eq!(entities.record_count(), 3);
    assert!(!entities.is_empty());
    for key in [first, ceiling, kept] {
        assert!(entities.is_alive(key));
        assert_eq!(entities.get(key).unwrap().stack, stone);
        assert!(matches!(
            entities.get_record(key),
            Some(EntityRecord::ItemDrop(_))
        ));
    }

    // Retiring the two drops through the sealed real FlowRunner/CommitExecutor
    // establishes a reusable generation and a permanently retired ID. This is
    // setup for cross-kind reuse, not a duplicate drop->drop regression case.
    let mut retired = PlannedTxBuilder::new(MutationCause::Tick);
    for entity in [first, ceiling] {
        retired.require(Precondition::EntityAlive { entity });
        retired.push(StateOp::DespawnEntity { entity }).unwrap();
    }
    let mut players = PlayerStore::new();
    let mut shared = SharedStore::new();
    let mut dispatcher = PostCommitDispatcher::new(64);
    {
        let mut executor = CommitExecutor::new(
            &mut world,
            &mut players,
            &mut entities,
            &mut shared,
            &mut dispatcher,
        );
        assert!(matches!(
            FlowRunner::run(&mut executor, Ok(retired.build()), &mut NoDeclaredEvents),
            FlowOutcome::Applied(_)
        ));
    }
    assert!(!entities.is_alive(first));
    assert!(!entities.is_alive(ceiling));
    assert!(entities.is_alive(kept));
    assert_eq!(entities.len(), 1);
    assert_eq!(entities.record_count(), 1);
    assert_eq!(entities.iter().map(|r| r.key).collect::<Vec<_>>(), [kept]);
    assert_eq!(
        entities
            .records_iter()
            .map(EntityRecord::key)
            .collect::<Vec<_>>(),
        [kept]
    );
    let live = world.spatial().query_radius(pos, 0.0).unwrap().entries;
    assert_eq!(live.len(), 1);
    assert_eq!(
        (live[0].id, live[0].position),
        (SpatialId::Entity(kept), pos)
    );

    let mut candidate = entities.stage();
    // Invalid spawns cannot consume the reusable slot or next fresh ID.
    assert_eq!(
        candidate.spawn_living(pig, Uuid::from_u128(1), pos, rotation, 0.0),
        Err(StoreError::InvalidInput)
    );
    assert_eq!(
        candidate.spawn_living(pig, Uuid::from_u128(1), pos, rotation, f32::NAN),
        Err(StoreError::InvalidInput)
    );
    assert_eq!(
        candidate.spawn_living(
            pig,
            Uuid::from_u128(1),
            Vec3d::new(f64::NAN, 64.0, 1.5),
            rotation,
            10.0
        ),
        Err(StoreError::InvalidInput)
    );
    assert_eq!(
        candidate.spawn_living(
            pig,
            Uuid::from_u128(1),
            pos,
            Rotation {
                yaw: f32::INFINITY,
                pitch: 0.0
            },
            10.0
        ),
        Err(StoreError::InvalidInput)
    );
    assert_eq!(
        candidate.spawn_projectile(
            arrow,
            Uuid::from_u128(2),
            pos,
            Vec3d::new(0.0, f64::NAN, 0.0),
            Some(first)
        ),
        Err(StoreError::InvalidInput)
    );
    assert_eq!(candidate.record_count(), 1);
    assert!(candidate.spatial_changes().is_empty());

    let living = candidate
        .spawn_living(pig, Uuid::from_u128(1), pos, rotation, 10.0)
        .unwrap();
    assert_eq!(
        living,
        EntityKey {
            id: first.id,
            r#gen: EntityGen(8)
        }
    );
    let projectile = candidate
        .spawn_projectile(arrow, Uuid::from_u128(2), pos, zero, Some(first))
        .unwrap();
    assert_eq!(
        projectile,
        EntityKey {
            id: EntityId(31),
            r#gen: EntityGen(0)
        }
    ); // ceiling ID cannot be reused
    assert_eq!(candidate.record_count(), 3);
    assert_eq!(
        candidate
            .records_iter()
            .map(EntityRecord::key)
            .collect::<Vec<_>>(),
        [living, kept, projectile]
    );
    assert!(candidate.get_record(first).is_none());
    assert!(candidate.get(kept).is_some());
    assert!(candidate.get(living).is_none());
    assert!(candidate.get(projectile).is_none());
    assert!(matches!(
        candidate.get_record(living),
        Some(EntityRecord::Living(_))
    ));
    assert!(matches!(
        candidate.get_record(projectile),
        Some(EntityRecord::Projectile(_))
    ));
    assert_eq!(
        candidate
            .get_record(projectile)
            .unwrap()
            .as_projectile()
            .unwrap()
            .owner,
        Some(first)
    );

    let before = candidate.records_iter().cloned().collect::<Vec<_>>();
    assert_eq!(candidate.despawn(living), Err(StoreError::MissingEntity));
    assert_eq!(
        candidate.set_drop_stack(projectile, stone.clone(), None, None),
        Err(StoreError::MissingEntity)
    );
    assert_eq!(
        candidate.tick_drop_timers(projectile, 1, 0),
        Err(StoreError::MissingEntity)
    );
    assert_eq!(
        candidate.set_living_pose_and_health(first, pos, zero, rotation, 5.0, true),
        Err(StoreError::MissingEntity)
    );
    assert_eq!(
        candidate.set_living_pose_and_health(projectile, pos, zero, rotation, 5.0, true),
        Err(StoreError::WrongOperation)
    );
    assert_eq!(
        candidate.set_projectile_motion(living, pos, zero, true, 1),
        Err(StoreError::WrongOperation)
    );
    for health in [f32::NAN, -1.0, 11.0] {
        assert_eq!(
            candidate.set_living_pose_and_health(living, pos, zero, rotation, health, true),
            Err(StoreError::InvalidInput)
        );
    }
    assert_eq!(
        candidate.set_living_pose_and_health(
            living,
            pos,
            Vec3d::new(f64::INFINITY, 0.0, 0.0),
            rotation,
            5.0,
            true
        ),
        Err(StoreError::InvalidInput)
    );
    assert_eq!(
        candidate.set_projectile_motion(
            projectile,
            Vec3d::new(f64::NAN, 64.0, 0.0),
            zero,
            false,
            1
        ),
        Err(StoreError::InvalidInput)
    );
    assert_eq!(
        candidate.records_iter().cloned().collect::<Vec<_>>(),
        before
    );

    let living_pos = Vec3d::new(3.5, 64.0, 1.5);
    let projectile_pos = Vec3d::new(4.5, 65.0, 1.5);
    let velocity = Vec3d::new(0.25, 0.5, 0.0);
    let rotated = Rotation {
        yaw: 30.0,
        pitch: -15.0,
    };
    assert_eq!(
        candidate.set_living_pose_and_health(living, living_pos, velocity, rotated, 5.0, true),
        Ok(true)
    );
    assert_eq!(
        candidate.set_projectile_motion(projectile, projectile_pos, velocity, true, 12),
        Ok(true)
    );
    assert_eq!(
        candidate.set_projectile_motion(projectile, projectile_pos, velocity, true, 12),
        Ok(false)
    );

    // Actual runtime -> per-kind save representation; persisted worker and
    // restoration of new kinds are not available in the R425 scope.
    let living_record = candidate.get_record(living).unwrap().as_living().unwrap();
    let saved = LivingSaveRecord::from(living_record);
    assert_eq!(
        (
            saved.key,
            saved.entity_type,
            saved.uuid,
            saved.pos,
            saved.velocity,
            saved.rot,
            saved.health,
            saved.max_health,
            saved.on_ground,
            saved.ai_cooldown_ticks
        ),
        (
            living,
            pig,
            Uuid::from_u128(1),
            living_pos,
            velocity,
            rotated,
            5.0,
            10.0,
            true,
            0
        )
    );
    assert_eq!(
        serde_json::from_slice::<LivingSaveRecord>(&serde_json::to_vec(&saved).unwrap()).unwrap(),
        saved
    );
    let projectile_record = candidate
        .get_record(projectile)
        .unwrap()
        .as_projectile()
        .unwrap();
    let saved = ProjectileSaveRecord::from(projectile_record);
    assert_eq!(
        (
            saved.key,
            saved.entity_type,
            saved.uuid,
            saved.pos,
            saved.velocity,
            saved.owner,
            saved.in_ground,
            saved.age_ticks
        ),
        (
            projectile,
            arrow,
            Uuid::from_u128(2),
            projectile_pos,
            velocity,
            Some(first),
            true,
            12
        )
    );
    assert_eq!(
        serde_json::from_slice::<ProjectileSaveRecord>(&serde_json::to_vec(&saved).unwrap())
            .unwrap(),
        saved
    );

    assert!(matches!(
        candidate.despawn_record(kept).unwrap(),
        EntityRecord::ItemDrop(_)
    ));
    // New candidate kinds moved before commit coalesce to final-position
    // Inserts, not a manufactured Relocate of a supposedly live new kind.
    // Existing-drop removal is the real Remove proposal. SpatialEntry Eq
    // compares identity alone, so inspect every candidate position explicitly.
    let changes = candidate
        .spatial_changes()
        .into_iter()
        .map(|change| match change {
            SpatialChange::Insert(entry) => (true, entry.id, entry.position),
            SpatialChange::Remove(entry) => (false, entry.id, entry.position),
            SpatialChange::Relocate { .. } => panic!("no new-kind live preimage to relocate"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        changes,
        [
            (true, SpatialId::Entity(living), living_pos),
            (false, SpatialId::Entity(kept), pos),
            (true, SpatialId::Entity(projectile), projectile_pos)
        ]
    );
    assert_eq!(candidate.record_count(), 2);
    assert!(matches!(
        candidate.despawn_record(projectile).unwrap(),
        EntityRecord::Projectile(_)
    ));
    assert!(candidate.get_record(projectile).is_none());
    assert_eq!(
        candidate.despawn_record(projectile),
        Err(StoreError::MissingEntity)
    );
    assert_eq!(candidate.record_count(), 1);
    assert!(candidate.has_changes());
    drop(candidate); // Actual discard; no mint/commit path for these new kinds.

    // Real owner and index remain unchanged; the same free generational key
    // is still reusable by a new provisional stage after discard.
    assert_eq!(entities.len(), 1);
    assert_eq!(entities.record_count(), 1);
    assert!(entities.is_alive(kept));
    assert!(!entities.is_alive(living));
    assert!(!entities.is_alive(projectile));
    assert!(entities.get_record(living).is_none());
    assert_eq!(entities.get(kept).unwrap().stack, stone);
    let live = world.spatial().query_radius(pos, 20.0).unwrap().entries;
    assert_eq!(live.len(), 1);
    assert_eq!(
        (live[0].id, live[0].position),
        (SpatialId::Entity(kept), pos)
    );
    let mut retry = entities.stage();
    assert_eq!(
        retry
            .spawn_living(pig, Uuid::from_u128(3), pos, rotation, 10.0)
            .unwrap(),
        living
    );
}
