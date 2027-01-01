use std::collections::BTreeSet;

use arrow_sdk::{
    ChatText, EventAction, GetPlayerReply, HostCommand, HostEvent, Location, PlayerChat,
    PlayerJoin, PlayerName, PlayerRef, PluginContext, PluginEntry,
};

use super::{
    EventSubscriptions, SdkHost, SdkSnapshot, SnapshotBuilder, SnapshotError, SnapshotMetrics,
};

#[test]
fn zero_subscribers_skips_snapshot_capture_completely() {
    struct Unsubscribed;
    impl PluginEntry for Unsubscribed {
        fn id(&self) -> &str {
            "unsubscribed"
        }
        fn on_event(&mut self, _: &HostEvent, _: &mut PluginContext<'_>) -> EventAction {
            panic!("an unsubscribed plugin must not be invoked");
        }
    }

    let mut host = SdkHost::new(1);
    host.register_static(
        Box::new(Unsubscribed),
        EventSubscriptions::Only(BTreeSet::new()),
        &SdkSnapshot::empty(),
    )
    .unwrap();
    let source = |_: &mut SnapshotBuilder| -> Result<(), SnapshotError> {
        panic!("zero subscribers must never call the authoritative capture source");
    };
    let event = PlayerJoin {
        player: PlayerRef::from_host([1; 16], 1),
        name: PlayerName::new("Player").unwrap(),
        location: Location::new(0.0, 64.0, 0.0, 0.0, 0.0),
    };
    let result = host.dispatch_player_join(event, &source).unwrap();
    assert_eq!(result.invoked_callbacks, 0);
    assert!(result.batches.is_empty());
    assert!(result.faults.is_empty());
    assert_eq!(host.snapshot_metrics(), SnapshotMetrics::default());
}

#[test]
fn player_join_and_chat_events_deliver_to_real_plugin_entry_and_collect_commands() {
    struct Listener;
    impl PluginEntry for Listener {
        fn id(&self) -> &str {
            "listener"
        }
        fn on_event(&mut self, event: &HostEvent, ctx: &mut PluginContext<'_>) -> EventAction {
            match event {
                HostEvent::PlayerJoin(join) => {
                    let player = ctx
                        .get_player(join.player.uuid())
                        .expect("joined player snapshot");
                    assert_eq!(player.player, join.player);
                    assert_eq!(player.name, join.name);
                    assert_eq!(player.location, join.location);
                    ctx.send_message(join.player, ChatText::new("welcome").unwrap());
                    EventAction::Continue
                }
                HostEvent::PlayerChat(chat) => {
                    let player = ctx
                        .get_player(chat.player.uuid())
                        .expect("chat sender snapshot");
                    assert_eq!(player.player, chat.player);
                    assert_eq!(player.name, chat.name);
                    ctx.send_message(chat.player, chat.message.clone());
                    EventAction::Cancel
                }
                _ => panic!("unexpected N2 event"),
            }
        }
    }

    let mut host = SdkHost::new(1);
    let startup = host
        .register_static(
            Box::new(Listener),
            EventSubscriptions::default(),
            &SdkSnapshot::empty(),
        )
        .unwrap();
    assert!(startup.commands().is_empty());
    let row = GetPlayerReply {
        player: PlayerRef::from_host([9; 16], 7),
        name: PlayerName::new("Steve").unwrap(),
        location: Location::new(1.0, 66.0, 2.0, 90.0, 0.0),
        on_ground: true,
        messages_delivered: 0, // This new-player fixture has had no prior delivery.
    };
    let source = |builder: &mut SnapshotBuilder| builder.push_player(row.clone());
    let join = host
        .dispatch_player_join(
            PlayerJoin {
                player: row.player,
                name: row.name.clone(),
                location: row.location,
            },
            &source,
        )
        .unwrap();
    assert_eq!(join.action, EventAction::Continue);
    assert_eq!(join.invoked_callbacks, 1);
    assert!(join.faults.is_empty());
    assert_eq!(join.batches.len(), 1);
    assert_eq!(join.batches[0].plugin_id, "listener");
    assert!(
        matches!(join.batches[0].batch.commands(), [HostCommand::SendMessage(command)]
        if command.player == row.player && command.text.as_str() == "welcome")
    );

    let message = ChatText::new("hello").unwrap();
    let chat = host
        .dispatch_player_chat(
            PlayerChat {
                player: row.player,
                name: row.name.clone(),
                message: message.clone(),
            },
            &source,
        )
        .unwrap();
    assert_eq!(chat.action, EventAction::Cancel);
    assert_eq!(chat.invoked_callbacks, 1);
    assert!(chat.faults.is_empty());
    assert_eq!(chat.batches.len(), 1);
    assert!(
        matches!(chat.batches[0].batch.commands(), [HostCommand::SendMessage(command)]
        if command.player == row.player && command.text == message)
    );
    assert_eq!(
        host.snapshot_metrics(),
        SnapshotMetrics {
            capture_attempts: 2,
            capture_successes: 2,
            overflow_failures: 0,
        }
    );
}

#[test]
fn block_break_pre_event_cancel_aborts_commit_and_records_zero_overflows() {
    use arrow_game::change::{
        MutationCause, PlannedTxBuilder, PreEventSpec, Precondition, RejectCode, ResyncHint,
        StateOp,
    };
    use arrow_game::types::{BlockPos, BlockStateId};
    use arrow_sdk::abi::{BlockBreakEvent, BlockCoord, NamespacedId, WorldRef, opcode};

    struct Canceller;
    impl PluginEntry for Canceller {
        fn id(&self) -> &str {
            "break-canceller"
        }
        fn on_event(&mut self, event: &HostEvent, ctx: &mut PluginContext<'_>) -> EventAction {
            let HostEvent::BlockBreakEvent(event) = event else {
                panic!("expected typed block break");
            };
            assert_eq!(event.block_id.as_str(), "minecraft:stone");
            assert_eq!(
                ctx.get_player(event.player.uuid()).unwrap().player,
                event.player
            );
            EventAction::Cancel
        }
    }

    let mut host = SdkHost::new(1);
    host.register_static(
        Box::new(Canceller),
        EventSubscriptions::Only(BTreeSet::from([opcode::BLOCK_BREAK_EVENT])),
        &SdkSnapshot::empty(),
    )
    .unwrap();
    let row = GetPlayerReply {
        player: PlayerRef::from_host([3; 16], 1),
        name: PlayerName::new("Miner").unwrap(),
        location: Location::new(0.0, 64.0, 0.0, 0.0, 0.0),
        on_ground: true,
        messages_delivered: 0, // A fresh-player fixture with no delivered messages.
    };
    let source = |builder: &mut SnapshotBuilder| builder.push_player(row.clone());
    let pos = BlockPos::new(0, 64, 1);
    // Exact pinned 26.3 generated blocks.json stone state id.
    let stone = BlockStateId(1);
    let event = HostEvent::BlockBreakEvent(BlockBreakEvent {
        world: WorldRef::new(0, 1).unwrap(),
        pos: BlockCoord::new(pos.x, pos.y, pos.z).unwrap(),
        block_id: NamespacedId::new("minecraft:stone").unwrap(),
        state_id: stone.0,
        player: row.player,
        exp_to_drop: 0,
        drop_items: true,
    });

    let mut builder = PlannedTxBuilder::new(MutationCause::PlayerAction);
    builder.require(Precondition::BlockStateIs {
        pos,
        expected: stone,
    });
    builder.pre_event(PreEventSpec {
        name: "BlockBreakEvent".into(),
    });
    builder.resync(ResyncHint::Block(pos));
    builder
        .push(StateOp::SetBlock {
            pos,
            state: BlockStateId::AIR,
        })
        .unwrap();
    let plan = builder.build();
    let dispatch = host.dispatch_pre_event(&event, &source).unwrap();
    assert_eq!(dispatch.invoked_callbacks, 1);
    assert!(dispatch.faults.is_empty());
    assert_eq!(dispatch.action, EventAction::Cancel);
    // Actual W3 typestate transition: no ApprovedTx is produced, therefore
    // no prepare/commit or receipt can be reached. This T1 is not a live-world
    // T2/T3 claim; the owner FlowRunner is verified separately when integrated.
    let reject = plan
        .approve(dispatch.pre_event_decision())
        .expect_err("cancel blocks approval");
    assert_eq!(reject.code, RejectCode::Cancelled);
    assert_eq!(reject.resync, Some(ResyncHint::Block(pos)));
    assert_eq!(
        host.snapshot_metrics(),
        SnapshotMetrics {
            capture_attempts: 1,
            capture_successes: 1,
            overflow_failures: 0,
        }
    );
}

#[test]
fn player_interact_event_projection_and_pre_post_policy_selection() {
    use std::path::Path;

    use super::{INTERACT_ACTION_RIGHT_CLICK_BLOCK, SdkHostError, project_item_stack_spec};
    use crate::official::OfficialData;
    use arrow_game::item::{ComponentPatchEntry, ItemStack, TextComponent};
    use arrow_sdk::abi::{BlockCoord, PlayerInteractEvent, WorldRef, opcode};
    use arrow_sdk::{EventContextState, EventDispatchPolicy, EventPhase};

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let official = OfficialData::load_from_env_or_root(root).expect("official 26.3 data");
    let empty = project_item_stack_spec(None, &official).unwrap();
    assert_eq!(empty.item_id.as_str(), "minecraft:air");
    assert_eq!(
        (empty.count, empty.damage, empty.component_count),
        (0, 0, 0)
    );
    assert!(empty.custom_name.is_none());

    let mut held = ItemStack::new(
        official.item_by_name("minecraft:diamond_pickaxe").unwrap(),
        1,
    );
    held.set_damage(4);
    held.components.unbreakable = ComponentPatchEntry::Remove;
    held.components.custom_name = ComponentPatchEntry::Add(TextComponent::Plain("Miner".into()));
    held.components
        .unknown_raw
        .insert("minecraft:repair_cost".into(), serde_json::json!(2));
    let item = project_item_stack_spec(Some(&held), &official).unwrap();
    assert_eq!(item.item_id.as_str(), "minecraft:diamond_pickaxe");
    assert_eq!((item.count, item.damage, item.component_count), (1, 4, 4));
    assert_eq!(item.custom_name.as_ref().unwrap().as_str(), "Miner");
    held.count = 100;
    assert!(matches!(
        project_item_stack_spec(Some(&held), &official),
        Err(SdkHostError::InvalidEvent(_))
    ));

    struct Listener(EventPhase);
    impl PluginEntry for Listener {
        fn id(&self) -> &str {
            if self.0 == EventPhase::PreCommit {
                "interact-pre"
            } else {
                "interact-post"
            }
        }
        fn event_policy(&self, _: u16) -> EventDispatchPolicy {
            EventDispatchPolicy {
                phase: self.0,
                ..EventDispatchPolicy::default()
            }
        }
        fn on_event(&mut self, _: &HostEvent, _: &mut PluginContext<'_>) -> EventAction {
            panic!("expected actual policy-aware callback");
        }
        fn on_event_with_state(
            &mut self,
            event: &HostEvent,
            state: EventContextState,
            _: &mut PluginContext<'_>,
        ) -> EventAction {
            assert_eq!(state.phase, EventPhase::PreCommit);
            assert_eq!(self.0, state.phase);
            assert!(!state.cancelled);
            let HostEvent::PlayerInteractEvent(event) = event else {
                panic!("expected typed interaction");
            };
            assert_eq!(event.action, INTERACT_ACTION_RIGHT_CLICK_BLOCK);
            assert_eq!(
                (event.hand, event.block_face, event.item.component_count),
                (1, 1, 4)
            );
            EventAction::Cancel
        }
    }

    let mut host = SdkHost::new(1);
    for phase in [EventPhase::PreCommit, EventPhase::PostCommit] {
        host.register_static(
            Box::new(Listener(phase)),
            EventSubscriptions::Only(BTreeSet::from([opcode::PLAYER_INTERACT_EVENT])),
            &SdkSnapshot::empty(),
        )
        .unwrap();
    }
    // Structural event only, not a live identity or receipt claim. The actual
    // owner supplies fresh player/world references and snapshot in T2/T3.
    let event = HostEvent::PlayerInteractEvent(PlayerInteractEvent {
        player: PlayerRef::from_host([4; 16], 1),
        world: WorldRef::new(0, 1).unwrap(),
        action: INTERACT_ACTION_RIGHT_CLICK_BLOCK,
        hand: 1,
        clicked_block: BlockCoord::new(0, 64, 0).unwrap(),
        block_face: 1,
        item,
    });
    let source = |_: &mut SnapshotBuilder| Ok(());
    let result = host.dispatch_pre_event(&event, &source).unwrap();
    assert_eq!(result.action, EventAction::Cancel);
    assert_eq!(result.invoked_callbacks, 1);
    assert!(result.faults.is_empty());
    assert!(matches!(
        host.dispatch_post_event(&event, &source),
        Err(SdkHostError::UnsupportedEvent(
            opcode::PLAYER_INTERACT_EVENT
        ))
    ));
    assert_eq!(
        host.snapshot_metrics(),
        SnapshotMetrics {
            capture_attempts: 1,
            capture_successes: 1,
            overflow_failures: 0,
        }
    );
}
