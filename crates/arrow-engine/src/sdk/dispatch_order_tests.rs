#[cfg(test)]
use std::collections::BTreeSet;
#[cfg(test)]
use std::sync::mpsc::{Sender, channel};

#[cfg(test)]
use arrow_sdk::{
    ChatText, EventAction, EventContextState, EventDispatchPolicy, EventPhase, EventPriority,
    GetPlayerReply, HostCommand, HostEvent, Location, PlayerChat, PlayerName, PlayerRef,
    PluginContext, PluginEntry, abi::opcode,
};

#[cfg(test)]
use super::{EventSubscriptions, SdkDispatch, SdkHost, SdkSnapshot, SnapshotBuilder};

#[cfg(test)]
struct Listener {
    id: &'static str,
    policy: EventDispatchPolicy,
    observed: Sender<(&'static str, EventContextState)>,
}

#[cfg(test)]
impl PluginEntry for Listener {
    fn id(&self) -> &str {
        self.id
    }

    fn event_policy(&self, event_opcode: u16) -> EventDispatchPolicy {
        assert_eq!(event_opcode, opcode::PLAYER_CHAT);
        self.policy
    }

    fn on_event(&mut self, _: &HostEvent, _: &mut PluginContext<'_>) -> EventAction {
        panic!("actual state-aware callback must be invoked");
    }

    fn on_event_with_state(
        &mut self,
        event: &HostEvent,
        state: EventContextState,
        ctx: &mut PluginContext<'_>,
    ) -> EventAction {
        let HostEvent::PlayerChat(chat) = event else {
            panic!("unexpected event");
        };
        assert_eq!(
            ctx.get_player(chat.player.uuid()).unwrap().player,
            chat.player
        );
        self.observed.send((self.id, state)).unwrap();
        ctx.send_message(chat.player, ChatText::new(self.id).unwrap());
        if (self.id == "cancel" && chat.message.as_str() == "cancel")
            || state.phase == EventPhase::Monitor
        {
            EventAction::Cancel
        } else {
            EventAction::Continue
        }
    }
}

#[cfg(test)]
fn assert_commands(dispatch: &SdkDispatch, player: PlayerRef, expected: &[&str]) {
    assert!(dispatch.faults.is_empty());
    assert_eq!(dispatch.batches.len(), expected.len());
    for (actual, id) in dispatch.batches.iter().zip(expected) {
        assert_eq!(actual.plugin_id.as_str(), *id);
        assert!(matches!(
            actual.batch.commands(), [HostCommand::SendMessage(command)]
                if command.player == player && command.text.as_str() == *id
        ));
        assert_eq!(actual.batch.dropped(), 0);
    }
}

#[cfg(test)]
#[test]
fn event_dispatch_priority_cancel_ignore_and_monitor_discard() {
    use EventPhase::{Monitor, PostCommit, PreCommit};
    use EventPriority::{High, Highest, Low, Lowest, Normal};

    let (send, recv) = channel();
    let mut host = SdkHost::new(1);
    // Deliberately shuffled priority and phase; equal priorities keep actual
    // registration order. Monitor priority normalizes a legacy PreCommit policy.
    for (id, priority, phase, ignore_cancelled) in [
        ("high-ignore", High, PreCommit, true),
        ("monitor", EventPriority::Monitor, PreCommit, false),
        ("normal-b", Normal, PreCommit, false),
        ("post-high", Highest, PostCommit, false),
        ("cancel", Low, PreCommit, false),
        ("normal-a", Normal, PreCommit, false),
        ("first", Lowest, PreCommit, true),
        ("post-low", Lowest, PostCommit, false),
        ("last", Highest, PreCommit, false),
    ] {
        let startup = host
            .register_static(
                Box::new(Listener {
                    id,
                    policy: EventDispatchPolicy {
                        priority,
                        phase,
                        ignore_cancelled,
                    },
                    observed: send.clone(),
                }),
                EventSubscriptions::Only(BTreeSet::from([opcode::PLAYER_CHAT])),
                &SdkSnapshot::empty(),
            )
            .unwrap();
        assert!(startup.commands().is_empty());
    }
    let row = GetPlayerReply {
        player: PlayerRef::from_host([9; 16], 7),
        name: PlayerName::new("Speaker").unwrap(),
        location: Location::new(0.0, 65.0, 0.0, 0.0, 0.0),
        on_ground: true,
        // New isolated snapshot fixture has no preceding delivery.
        messages_delivered: 0,
    };
    let source = |b: &mut SnapshotBuilder| b.push_player(row.clone());
    let event = |message: &str| {
        HostEvent::PlayerChat(PlayerChat {
            player: row.player,
            name: row.name.clone(),
            message: ChatText::new(message).unwrap(),
        })
    };
    let cancelled = host.dispatch_pre_event(&event("cancel"), &source).unwrap();
    assert_eq!(cancelled.action, EventAction::Cancel);
    assert_eq!(cancelled.invoked_callbacks, 5);
    assert_eq!(cancelled.monitor_rejected_commands, 0);
    let cancelled_trace: Vec<_> = recv.try_iter().collect();
    let state = |phase, priority, cancelled| EventContextState {
        phase,
        priority,
        cancelled,
    };
    assert_eq!(
        cancelled_trace,
        vec![
            ("first", state(PreCommit, Lowest, false)),
            ("cancel", state(PreCommit, Low, false)),
            ("normal-b", state(PreCommit, Normal, true)),
            ("normal-a", state(PreCommit, Normal, true)),
            ("last", state(PreCommit, Highest, true)),
        ]
    );
    assert_commands(
        &cancelled,
        row.player,
        &["first", "cancel", "normal-b", "normal-a", "last"],
    );

    let allowed = event("allow");
    let pre = host.dispatch_pre_event(&allowed, &source).unwrap();
    assert_eq!(pre.action, EventAction::Continue);
    assert_eq!(pre.invoked_callbacks, 6);
    assert_eq!(pre.monitor_rejected_commands, 0);
    assert_eq!(
        recv.try_iter().collect::<Vec<_>>(),
        vec![
            ("first", state(PreCommit, Lowest, false)),
            ("cancel", state(PreCommit, Low, false)),
            ("normal-b", state(PreCommit, Normal, false)),
            ("normal-a", state(PreCommit, Normal, false)),
            ("high-ignore", state(PreCommit, High, false)),
            ("last", state(PreCommit, Highest, false)),
        ]
    );
    assert_commands(
        &pre,
        row.player,
        &[
            "first",
            "cancel",
            "normal-b",
            "normal-a",
            "high-ignore",
            "last",
        ],
    );

    // Only the non-cancelled event reaches the owner-settled post boundary.
    let post = host.dispatch_post_event(&allowed, &source).unwrap();
    assert_eq!(post.action, EventAction::Continue);
    assert_eq!(post.invoked_callbacks, 3);
    assert_eq!(post.monitor_rejected_commands, 1);
    assert_eq!(
        recv.try_iter().collect::<Vec<_>>(),
        vec![
            ("post-low", state(PostCommit, Lowest, false)),
            ("post-high", state(PostCommit, Highest, false)),
            ("monitor", state(Monitor, EventPriority::Monitor, false)),
        ]
    );
    assert_commands(&post, row.player, &["post-low", "post-high"]);
    assert_eq!(host.snapshot_metrics().capture_successes, 3);
    assert_eq!(host.snapshot_metrics().overflow_failures, 0);
    assert_eq!(host.pending_snapshots(), 0);
    let stopped = host.shutdown();
    assert_eq!(stopped.len(), 9);
    assert!(stopped.iter().all(|p| p.state.is_ok() && p.disable.is_ok()));
}
