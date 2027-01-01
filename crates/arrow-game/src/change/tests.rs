use super::*;
use crate::item::{ItemStack, SlotIndex};
use crate::types::{
    BlockPos, BlockStateId, ConnGen, EntityGen, EntityId, EntityKey, Footprint, InventoryRev,
    ItemId, PlayerId, Rotation, Vec3d,
};
use std::collections::BTreeMap;

const POS: BlockPos = BlockPos { x: 3, y: 64, z: -1 };
const PLAYER: PlayerId = PlayerId(17);
const OLD: BlockStateId = BlockStateId(2);
const NEW: BlockStateId = BlockStateId(3);

/// Independent in-memory state owner: verifies actual preimages, stages an
/// atomic block replacement and owns real reservation and isolation ledgers.
struct BlockBackend {
    blocks: BTreeMap<BlockPos, BlockStateId>,
    grants: BTreeMap<u64, ReservationRequest>,
    dirty_isolation: BTreeMap<u64, BlockPos>,
    next_ticket: u64,
    fail_after_write: bool,
    apply_calls: usize,
}

impl BlockBackend {
    fn new() -> Self {
        Self {
            blocks: BTreeMap::from([(POS, OLD)]),
            grants: BTreeMap::new(),
            dirty_isolation: BTreeMap::new(),
            next_ticket: 1,
            fail_after_write: false,
            apply_calls: 0,
        }
    }
}

impl PreconditionVerifier for BlockBackend {
    fn matches(&self, condition: &Precondition) -> bool {
        match condition {
            Precondition::BlockStateIs { pos, expected } => self.blocks.get(pos) == Some(expected),
            Precondition::BlockEntityGenIs { .. }
            | Precondition::InventoryRevIs { .. }
            | Precondition::ToolEpochIs { .. }
            | Precondition::ConnGenIs { .. }
            | Precondition::EntityAlive { .. }
            | Precondition::DropStackIs { .. }
            | Precondition::MiningSessionIs { .. }
            | Precondition::PlayerAbilitiesAre { .. }
            | Precondition::PlayerCursorIs { .. }
            | Precondition::ContainerRevIs { .. }
            | Precondition::ContainerSlotIs { .. }
            | Precondition::BlockEntityFieldIs { .. } => false,
        }
    }
}

impl TransactionBackend for BlockBackend {
    fn reserve(&mut self, request: ReservationRequest) -> Result<Reservations, Reject> {
        if request.drop_slots != 0 {
            return Err(Reject::new(
                RejectCode::ReservationFailed,
                "test world has no drop allocator",
                None,
            ));
        }
        let id = self.next_ticket;
        self.next_ticket += 1;
        self.grants.insert(id, request);
        Ok(Reservations::new(request, id))
    }

    fn release(&mut self, reservation: Reservations) {
        assert_eq!(
            self.grants.remove(&reservation.ticket()),
            Some(reservation.request())
        );
    }

    fn apply(&mut self, tx: &PreparedTx, _mint: &CommitMint) -> BackendOutcome {
        self.apply_calls += 1;
        if self.grants.get(&tx.reservations().ticket()) != Some(&tx.reservations().request()) {
            return BackendOutcome::Rejected(Reject::new(
                RejectCode::ReservationFailed,
                "grant missing",
                None,
            ));
        }
        let mut staged = self.blocks.clone();
        for op in tx.operations() {
            match op {
                StateOp::SetBlock { pos, state } => {
                    assert!(tx.footprint().contains_block(*pos));
                    if !staged.contains_key(pos) {
                        return BackendOutcome::Rejected(Reject::new(
                            RejectCode::BackendRejected,
                            "block unloaded",
                            None,
                        ));
                    }
                    staged.insert(*pos, *state);
                }
                StateOp::SetPlayerSlot { .. }
                | StateOp::DamagePlayerHeldTool { .. }
                | StateOp::GivePlayerItem { .. }
                | StateOp::ClearPlayerInventory { .. }
                | StateOp::SpawnItemDrop { .. }
                | StateOp::DespawnEntity { .. }
                | StateOp::SetPlayerPosition { .. }
                | StateOp::SetPlayerGameMode { .. }
                | StateOp::SetPlayerFlight { .. }
                | StateOp::ApplyMobEffect { .. }
                | StateOp::RemoveMobEffect { .. }
                | StateOp::SetDropStack { .. }
                | StateOp::BeginMining { .. }
                | StateOp::UpdateMiningProgress { .. }
                | StateOp::ClearMining { .. }
                | StateOp::SelectPlayerHotbar { .. }
                | StateOp::SetPlayerCursor { .. }
                | StateOp::TickDropTimers { .. }
                | StateOp::SetContainerSlot { .. }
                | StateOp::SetBlockEntityField { .. }
                | StateOp::PlaceBlockEntity { .. }
                | StateOp::UpdateBlockEntityState { .. }
                | StateOp::RemoveBlockEntity { .. }
                | StateOp::SetDropMotion { .. } => {
                    return BackendOutcome::Rejected(Reject::new(
                        RejectCode::BackendRejected,
                        "not a block transaction",
                        None,
                    ));
                }
            }
        }
        if staged == self.blocks {
            return BackendOutcome::Unchanged;
        }
        self.blocks = staged;
        if self.fail_after_write {
            // Models an application whose acknowledgement/rollback failed after
            // the write. Keep the actual affected location quarantined.
            let id = self.next_ticket;
            self.next_ticket += 1;
            self.dirty_isolation.insert(id, POS);
            return BackendOutcome::Indeterminate(id);
        }
        BackendOutcome::Applied(ActualCommitWork::default())
    }
}

fn block_plan(expected: BlockStateId, desired: BlockStateId) -> PlannedTx {
    let mut b = PlannedTxBuilder::new(MutationCause::PlayerAction);
    b.resync(ResyncHint::Block(POS));
    b.require(Precondition::BlockStateIs { pos: POS, expected });
    b.push(StateOp::SetBlock {
        pos: POS,
        state: desired,
    })
    .expect("valid block plan");
    b.pre_event(PreEventSpec {
        name: "before-block".into(),
    });
    b.post_event(PostEventSpec {
        name: "after-block".into(),
    });
    b.build()
}

#[test]
fn happy_path() {
    let mut backend = BlockBackend::new();
    // A real but mismatched grant must be returned, never lost or applied.
    let validated = block_plan(OLD, NEW)
        .approve(PreEventDecision::Continue)
        .expect("approved")
        .validate(&backend)
        .expect("valid");
    let wrong = backend
        .reserve(ReservationRequest {
            neighbor_slots: 0,
            drop_slots: 0,
        })
        .expect("grant");
    let wrong_ticket = wrong.ticket();
    let error = validated
        .prepare(wrong)
        .expect_err("mismatched reservation");
    assert_eq!(error.reject.code, RejectCode::ReservationFailed);
    assert_eq!(error.reservations.ticket(), wrong_ticket);
    assert!(backend.grants.contains_key(&wrong_ticket));
    backend.release(error.reservations);
    assert!(backend.grants.is_empty());
    assert_eq!(backend.blocks[&POS], OLD);

    let planned = block_plan(OLD, NEW);
    assert_eq!(planned.pre_event().expect("pre-event").name, "before-block");
    let prepared = planned
        .approve(PreEventDecision::Continue)
        .expect("approved")
        .validate(&backend)
        .expect("valid")
        .prepare_with(&mut backend)
        .expect("reserved");
    assert_eq!(backend.blocks[&POS], OLD);
    assert_eq!(backend.grants.len(), 1);
    let CommitOutcome::Applied(receipt) = prepared.commit(&mut backend) else {
        panic!("real change required")
    };
    assert_eq!(backend.blocks[&POS], NEW);
    assert!(backend.grants.is_empty());
    assert!(receipt.footprint().contains_block(POS));
    let work = receipt.into_post_commit();
    assert_eq!(work.neighbor_updates, vec![POS]);
    assert!(work.dirty_chunks.contains(&POS.chunk_pos()));
    assert!(
        work.packet_hints
            .contains(&PublishHint::Resync(ResyncHint::Block(POS)))
    );
    assert_eq!(
        work.post_events,
        vec![PostEventSpec {
            name: "after-block".into()
        }]
    );
}

#[test]
fn pre_event_cancel_with_resync() {
    let backend = BlockBackend::new();
    let reject = match block_plan(OLD, NEW).approve(PreEventDecision::Cancel) {
        Err(reject) => reject,
        Ok(_) => panic!("cancel cannot approve"),
    };
    assert_eq!(reject.code, RejectCode::Cancelled);
    assert_eq!(reject.resync, Some(ResyncHint::Block(POS)));
    assert_eq!(backend.blocks[&POS], OLD);
    assert!(backend.grants.is_empty());
    assert_eq!(backend.apply_calls, 0);
}

#[test]
fn precondition_mismatch_reject_without_refiring_pre_event() {
    let mut backend = BlockBackend::new();
    let mut event_calls = 0;
    let plan = block_plan(OLD, NEW);
    if plan.pre_event().is_some() {
        event_calls += 1;
    }
    let prepared = plan
        .approve(PreEventDecision::Continue)
        .expect("approved")
        .validate(&backend)
        .expect("valid")
        .prepare_with(&mut backend)
        .expect("reserved");
    let replacement = BlockStateId(4);
    backend.blocks.insert(POS, replacement);
    let CommitOutcome::Rejected(reject) = prepared.commit(&mut backend) else {
        panic!("stale transaction applied")
    };
    assert_eq!(reject.code, RejectCode::StalePrecondition);
    assert_eq!(reject.resync, Some(ResyncHint::Block(POS)));
    assert_eq!(backend.blocks[&POS], replacement);
    assert_eq!(backend.apply_calls, 0);
    assert_eq!(event_calls, 1);
    assert!(backend.grants.is_empty());
}

#[test]
fn unchanged_idempotency() {
    let mut backend = BlockBackend::new();
    let prepared = block_plan(OLD, NEW)
        .approve(PreEventDecision::Continue)
        .expect("approved")
        .validate(&backend)
        .expect("valid")
        .prepare_with(&mut backend)
        .expect("reserved");
    assert!(matches!(
        prepared.commit(&mut backend),
        CommitOutcome::Applied(_)
    ));
    let prepared = block_plan(NEW, NEW)
        .approve(PreEventDecision::Continue)
        .expect("approved")
        .validate(&backend)
        .expect("valid")
        .prepare_with(&mut backend)
        .expect("reserved");
    let CommitOutcome::Unchanged(evidence) = prepared.commit(&mut backend) else {
        panic!("already true must not be Applied")
    };
    assert!(evidence.footprint().contains_block(POS));
    assert_eq!(backend.blocks[&POS], NEW);
    assert_eq!(backend.apply_calls, 2);
    assert!(backend.grants.is_empty());
}

#[test]
fn indeterminate_ticket_isolation() {
    let mut backend = BlockBackend::new();
    backend.fail_after_write = true;
    let prepared = block_plan(OLD, NEW)
        .approve(PreEventDecision::Continue)
        .expect("approved")
        .validate(&backend)
        .expect("valid")
        .prepare_with(&mut backend)
        .expect("reserved");
    let CommitOutcome::Indeterminate(ticket) = prepared.commit(&mut backend) else {
        panic!("uncertain state must be quarantined")
    };
    assert_eq!(backend.dirty_isolation[&ticket.id()], POS);
    assert_eq!(backend.blocks[&POS], NEW);
    assert_eq!(backend.apply_calls, 1);
    assert!(backend.grants.is_empty());
}

#[test]
fn footprint_completeness() {
    let mut b = PlannedTxBuilder::new(MutationCause::Command);
    let actual_write = StateOp::SetBlock {
        pos: POS,
        state: NEW,
    };
    assert!(!actual_write.fits_footprint(&Footprint::new()));
    let entity = EntityKey {
        id: EntityId(77),
        r#gen: EntityGen(5),
    };
    let position = Vec3d {
        x: -17.0,
        y: 64.0,
        z: 1.0,
    };
    b.require(Precondition::InventoryRevIs {
        player: PLAYER,
        expected: InventoryRev(1),
    });
    b.require(Precondition::ConnGenIs {
        player: PLAYER,
        expected: ConnGen(2),
    });
    b.push(StateOp::SetBlock {
        pos: POS,
        state: NEW,
    })
    .expect("block");
    b.push(StateOp::SetPlayerSlot {
        player: PLAYER,
        slot: SlotIndex(0),
        item: Some(ItemStack::new(ItemId(5), 1)),
    })
    .expect("slot");
    b.push(StateOp::SetPlayerPosition {
        player: PLAYER,
        position,
        rotation: Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
        on_ground: None,
    })
    .expect("movement");
    b.push(StateOp::DespawnEntity { entity }).expect("entity");
    b.push(StateOp::BeginMining {
        player: PLAYER,
        target: POS,
        expected_state: OLD,
        start_tick: 40,
        held_slot: SlotIndex(0),
        tool_epoch: 1,
        progress: 0.0,
    })
    .expect("mining");
    b.push(StateOp::UpdateMiningProgress {
        player: PLAYER,
        progress: 0.5,
        delayed: false,
    })
    .expect("update mining");
    b.push(StateOp::ClearMining { player: PLAYER })
        .expect("clear mining");
    b.push(StateOp::RemoveMobEffect {
        player: PLAYER,
        effect: None,
    })
    .expect("effect removal");
    b.push_drop(StateOp::SpawnItemDrop {
        position,
        velocity: Vec3d {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
        item: ItemStack::new(ItemId(5), 1),
        pickup_delay_ticks: 10,
        pickup_owner: None,
    })
    .expect("drop");
    b.pre_event(PreEventSpec {
        name: "before-drop".into(),
    });
    let planned = b.build();
    let drop_chunk = BlockPos {
        x: -17,
        y: 64,
        z: 1,
    }
    .chunk_pos();
    assert!(planned.footprint().contains_block(POS));
    assert!(actual_write.fits_footprint(planned.footprint()));
    assert!(planned.footprint().contains_chunk(POS.chunk_pos()));
    assert!(planned.footprint().contains_chunk(drop_chunk));
    assert!(planned.footprint().contains_player(PLAYER));
    assert!(planned.footprint().contains_entity(entity.id));
    assert_eq!(planned.operations().len(), 9);
    // An event-suppressed drop must not reserve an entity slot or dirty its
    // chunk. The genuine surviving ops still define the footprint.
    struct ReadOnly;
    impl PreconditionVerifier for ReadOnly {
        fn matches(&self, condition: &Precondition) -> bool {
            matches!(
                condition,
                Precondition::InventoryRevIs {
                    player: PLAYER,
                    expected: InventoryRev(1)
                } | Precondition::ConnGenIs {
                    player: PLAYER,
                    expected: ConnGen(2)
                }
            )
        }
    }
    let validated = planned
        .approve(PreEventDecision::OverrideDrop(false))
        .expect("drop override")
        .validate(&ReadOnly)
        .expect("preimages");
    let request = validated.reservation_request();
    assert_eq!(request.neighbor_slots, 1);
    assert_eq!(request.drop_slots, 0);
    assert_eq!(validated.operations().len(), 8);
    assert!(!validated.footprint().contains_chunk(drop_chunk));
    assert!(validated.footprint().contains_player(PLAYER));
    assert!(validated.footprint().contains_entity(entity.id));

    // A live owner can report a resolved allocation/removal chunk separately
    // from the plan. Preserve the full entity key in publication hints.
    let resolved_chunk = BlockPos {
        x: 81,
        y: 64,
        z: 97,
    }
    .chunk_pos();
    let mut actual = ActualCommitWork::default();
    actual.record_entity_change(entity, resolved_chunk);
    assert!(actual.footprint.contains_entity(entity.id));
    assert!(actual.footprint.contains_chunk(resolved_chunk));
    assert!(actual.dirty_chunks.contains(&resolved_chunk));
    assert_eq!(actual.packet_hints, vec![PublishHint::Entity(entity)]);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "legacy scenario keeps the full assertion sequence together"
)]
fn change_tx_v3_hotbar_cursor_and_drop_timers_footprint_and_preconditions() {
    use crate::item::InventoryRead;
    use crate::test_support::{MemoryPlayer, MemoryTxRunner};
    use crate::types::GameMode;

    let mut runner = MemoryTxRunner::default();
    let conn = ConnGen(30);
    assert!(
        runner
            .players
            .insert(
                PLAYER,
                MemoryPlayer::new(
                    conn,
                    Vec3d::new(0.0, 64.0, 0.0),
                    Rotation {
                        yaw: 0.0,
                        pitch: 0.0
                    },
                    GameMode::Survival,
                    false,
                )
            )
            .is_none()
    );
    let original = &runner
        .players
        .get(PLAYER)
        .expect("admitted player")
        .inventory;
    let rev = original.revision();
    let epoch = original.tool_swap_epoch();
    let selected = original.held_slot();
    assert_eq!(selected, SlotIndex(0));

    let position = Vec3d::new(-17.0, 64.0, 1.0);
    let chunk = BlockPos {
        x: -17,
        y: 64,
        z: 1,
    }
    .chunk_pos();
    let dropped = ItemStack::new(ItemId(5), 2);
    let mut spawn = PlannedTxBuilder::new(MutationCause::Command);
    spawn
        .push(StateOp::SpawnItemDrop {
            position,
            velocity: Vec3d::new(0.0, 0.0, 0.0),
            item: dropped.clone(),
            pickup_delay_ticks: 32767,
            pickup_owner: Some(PLAYER),
        })
        .expect("valid owned drop");
    let spawn = spawn.build();
    assert!(spawn.footprint().contains_chunk(chunk));
    let CommitOutcome::Applied(receipt) = runner.run(spawn, PreEventDecision::Continue) else {
        panic!("owned drop must actually spawn");
    };
    let entity = runner
        .entities
        .drops()
        .next()
        .expect("allocated drop")
        .entity;
    assert!(receipt.footprint().contains_entity(entity.id));
    let live = runner.entities.drop(entity).expect("allocated live drop");
    assert_eq!(live.pickup_owner, Some(PLAYER));
    assert_eq!(live.pickup_delay_ticks, 32767);
    assert_eq!(live.age_ticks, 0);

    let cursor = ItemStack::new(ItemId(7), 1);
    let mut builder = PlannedTxBuilder::new(MutationCause::PlayerAction);
    builder.resync(ResyncHint::PlayerInventory(PLAYER));
    builder.require(Precondition::ConnGenIs {
        player: PLAYER,
        expected: conn,
    });
    builder.require(Precondition::ToolEpochIs {
        player: PLAYER,
        slot: selected,
        expected: epoch,
    });
    builder.require(Precondition::PlayerCursorIs {
        player: PLAYER,
        expected: None,
    });
    builder.require(Precondition::EntityAlive { entity });
    builder.require(Precondition::DropStackIs {
        entity,
        expected: dropped.clone(),
    });
    builder
        .push(StateOp::SelectPlayerHotbar {
            player: PLAYER,
            slot: 8,
        })
        .expect("hotbar");
    builder
        .push(StateOp::SetPlayerCursor {
            player: PLAYER,
            item: Some(cursor.clone()),
        })
        .expect("cursor");
    builder
        .push(StateOp::TickDropTimers {
            entity,
            age_ticks: -32768,
            pickup_delay_ticks: 32767,
        })
        .expect("exact infinite timer sentinels");
    let plan = builder.build();
    assert!(plan.footprint().contains_player(PLAYER));
    assert!(plan.footprint().contains_entity(entity.id));
    assert!(
        plan.operations()
            .iter()
            .all(|op| op.fits_footprint(plan.footprint()))
    );
    assert!(
        plan.operations()
            .iter()
            .all(|op| !op.fits_footprint(&Footprint::new()))
    );
    let CommitOutcome::Applied(receipt) = runner.run(plan, PreEventDecision::Continue) else {
        panic!("actual hotbar, cursor and timers must commit together");
    };
    let live_player = runner.players.get(PLAYER).expect("player");
    assert_eq!(live_player.inventory.held_slot(), SlotIndex(8));
    assert_eq!(live_player.inventory.tool_swap_epoch(), epoch + 1);
    // Hotbar selection and cursor state are independent of slot contents.
    assert_eq!(live_player.inventory.revision(), rev);
    assert_eq!(live_player.cursor_item.as_ref(), Some(&cursor));
    let live = runner.entities.drop(entity).expect("drop");
    assert_eq!(live.age_ticks, -32768);
    assert_eq!(live.pickup_delay_ticks, 32767);
    assert_eq!(live.pickup_owner, Some(PLAYER));
    let work = receipt.into_post_commit();
    assert!(work.dirty_chunks.contains(&chunk));
    assert!(
        !work.packet_hints.contains(&PublishHint::Entity(entity)),
        "timer-only updates must not fabricate a visual entity change"
    );

    let mut stale = PlannedTxBuilder::new(MutationCause::PlayerAction);
    stale.resync(ResyncHint::PlayerInventory(PLAYER));
    stale.require(Precondition::PlayerCursorIs {
        player: PLAYER,
        expected: None,
    });
    stale
        .push(StateOp::SelectPlayerHotbar {
            player: PLAYER,
            slot: 0,
        })
        .expect("valid slot");
    stale
        .push(StateOp::SetPlayerCursor {
            player: PLAYER,
            item: None,
        })
        .expect("clear cursor");
    let result = runner.run(stale.build(), PreEventDecision::Continue);
    assert!(
        matches!(result, CommitOutcome::Rejected(ref r) if r.code == RejectCode::StalePrecondition
        && r.resync == Some(ResyncHint::PlayerInventory(PLAYER)))
    );
    let current = runner.players.get(PLAYER).expect("player");
    assert_eq!(current.cursor_item.as_ref(), Some(&cursor));
    assert_eq!(current.inventory.held_slot(), SlotIndex(8));
    assert_eq!(current.inventory.revision(), rev);

    // Optional timer updates retain the signed infinite age and pickup owner.
    let mut restack = PlannedTxBuilder::new(MutationCause::Tick);
    restack.require(Precondition::EntityAlive { entity });
    restack.require(Precondition::DropStackIs {
        entity,
        expected: dropped.clone(),
    });
    let mut remainder = dropped;
    remainder.count = 1;
    restack
        .push(StateOp::SetDropStack {
            entity,
            item: remainder.clone(),
            pickup_delay_ticks: Some(0),
            age_ticks: None,
        })
        .expect("valid drop stack update");
    assert!(matches!(
        runner.run(restack.build(), PreEventDecision::Continue),
        CommitOutcome::Applied(_)
    ));
    let updated = runner.entities.drop(entity).expect("same entity");
    assert_eq!(updated.item, remainder);
    assert_eq!(updated.age_ticks, -32768);
    assert_eq!(updated.pickup_delay_ticks, 0);
    assert_eq!(updated.pickup_owner, Some(PLAYER));

    let mut invalid = PlannedTxBuilder::new(MutationCause::PlayerAction);
    assert_eq!(
        invalid
            .push(StateOp::SelectPlayerHotbar {
                player: PLAYER,
                slot: 9
            })
            .expect_err("out-of-range hotbar")
            .code,
        RejectCode::InvalidInput
    );
    assert_eq!(
        invalid
            .push(StateOp::TickDropTimers {
                entity,
                age_ticks: -1,
                pickup_delay_ticks: 0
            })
            .expect_err("invalid age sentinel")
            .code,
        RejectCode::InvalidInput
    );
    assert_eq!(
        invalid
            .push(StateOp::TickDropTimers {
                entity,
                age_ticks: 1,
                pickup_delay_ticks: 32768
            })
            .expect_err("invalid pickup delay")
            .code,
        RejectCode::InvalidInput
    );
    let rejected = invalid.build();
    assert!(rejected.operations().is_empty());
    assert!(rejected.footprint().is_empty());
}

fn amendment_drop(item: ItemId) -> StateOp {
    StateOp::SpawnItemDrop {
        position: Vec3d::new(3.5, 64.0, -0.5),
        velocity: Vec3d::new(0.0, 0.0, 0.0),
        item: ItemStack::new(item, 1),
        pickup_delay_ticks: 0,
        pickup_owner: None,
    }
}

fn amendable_plan() -> PlannedTx {
    let mut builder = PlannedTxBuilder::new(MutationCause::PlayerAction);
    builder
        .resync(ResyncHint::Block(POS))
        .require(Precondition::BlockStateIs {
            pos: POS,
            expected: OLD,
        })
        .pre_event(PreEventSpec {
            name: "before-amendment".into(),
        })
        .post_event(PostEventSpec {
            name: "after-amendment".into(),
        })
        .packet_hint(PublishHint::Resync(ResyncHint::Block(POS)));
    builder.push_drop(amendment_drop(ItemId(1))).unwrap();
    builder
        .push(StateOp::SetBlock {
            pos: POS,
            state: NEW,
        })
        .unwrap();
    builder.push_drop(amendment_drop(ItemId(2))).unwrap();
    builder.build()
}

#[test]
fn replace_required_operation_preserves_event_override_and_rebuilds_work() {
    use crate::test_support::MemoryTxRunner;
    use crate::types::BlockRead;
    let other = BlockPos::new(33, 64, 1);
    for keep in [true, false] {
        let mut runner = MemoryTxRunner::default();
        runner.world.put_block(POS, OLD);
        runner.world.put_block(other, OLD);
        let plan = amendable_plan()
            .replace_required_operation(
                1,
                vec![
                    StateOp::SetBlock {
                        pos: POS,
                        state: NEW,
                    },
                    StateOp::SetBlock {
                        pos: other,
                        state: NEW,
                    },
                    amendment_drop(ItemId(3)),
                ],
                vec![Precondition::BlockStateIs {
                    pos: other,
                    expected: OLD,
                }],
            )
            .unwrap();
        assert_eq!(plan.pre_event().unwrap().name, "before-amendment");
        assert_eq!(plan.preconditions().len(), 2);
        assert!(plan.footprint().contains_block(other));
        let validated = plan
            .approve(PreEventDecision::OverrideDrop(keep))
            .unwrap()
            .validate(&runner)
            .unwrap();
        assert_eq!(
            validated.reservation_request(),
            ReservationRequest {
                neighbor_slots: 2,
                drop_slots: if keep { 3 } else { 1 },
            }
        );
        let prepared = validated.prepare_with(&mut runner).unwrap();
        assert_eq!(
            prepared
                .operations()
                .iter()
                .enumerate()
                .filter_map(|(i, _)| prepared.is_overridable_drop(i).then_some(i))
                .collect::<Vec<_>>(),
            if keep { vec![0, 4] } else { vec![] },
        );
        let CommitOutcome::Applied(receipt) = prepared.commit(&mut runner) else {
            panic!("real amended plan must commit");
        };
        assert_eq!(runner.world.block_state(POS), Some(NEW));
        assert_eq!(runner.world.block_state(other), Some(NEW));
        assert_eq!(
            runner
                .entities
                .drops()
                .map(|drop| drop.item.item)
                .collect::<Vec<_>>(),
            if keep {
                vec![ItemId(1), ItemId(3), ItemId(2)]
            } else {
                vec![ItemId(3)]
            }
        );
        let work = receipt.into_post_commit();
        assert_eq!(
            work.post_events,
            vec![PostEventSpec {
                name: "after-amendment".into()
            }]
        );
        assert!(
            work.packet_hints
                .contains(&PublishHint::Resync(ResyncHint::Block(POS)))
        );
        assert!(
            work.packet_hints
                .contains(&PublishHint::Resync(ResyncHint::Block(other)))
        );
        assert_eq!(work.neighbor_updates, vec![POS, other]);
    }
}

#[test]
fn replace_required_operation_rejects_bad_index_or_invalid_replacement() {
    for index in [0, 2, 3, usize::MAX] {
        let reject = amendable_plan()
            .replace_required_operation(index, Vec::new(), Vec::new())
            .unwrap_err();
        assert_eq!(reject.code, RejectCode::InvalidInput);
        assert_eq!(reject.resync, Some(ResyncHint::Block(POS)));
    }
    let mut invalid = amendment_drop(ItemId(3));
    if let StateOp::SpawnItemDrop { item, .. } = &mut invalid {
        item.count = 0;
    }
    let reject = amendable_plan()
        .replace_required_operation(1, vec![invalid], Vec::new())
        .unwrap_err();
    assert_eq!(reject.code, RejectCode::InvalidInput);
    assert_eq!(reject.resync, Some(ResyncHint::Block(POS)));
    let amended = amendable_plan()
        .replace_required_operation(1, Vec::new(), Vec::new())
        .unwrap();
    assert_eq!(amended.operations().len(), 2);
    let cancelled = amended.approve(PreEventDecision::Cancel).unwrap_err();
    assert_eq!(cancelled.resync, Some(ResyncHint::Block(POS)));
}
