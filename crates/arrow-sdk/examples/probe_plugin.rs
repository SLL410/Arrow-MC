//! A native plugin that obeys chat, used by the runtime's loader tests.
//!
//! `say <text>`, `tp <x> <y> <z> <yaw> <pitch>`, `where`, `hush` (cancel), `keep`, `stale`, `boom`
//! (panic after queueing), `flood <n>`, `nan`.
//! Block-break probes use the real state-aware event phases.

use std::{
    env,
    fs::OpenOptions,
    io::{self, Write},
};

use arrow_sdk::{
    ChatText, EventAction, EventContextState, EventDispatchPolicy, EventPhase, EventPriority,
    HostEvent, Location, OrderedMap, PlayerChat, PlayerRef, PluginContext, PluginEntry,
    abi::{BlockBreakEvent, opcode},
};

pub struct Probe {
    joins: u64,
    kept: OrderedMap<String, PlayerRef>,
    block_break_phase: Option<EventPhase>,
}

impl Default for Probe {
    fn default() -> Self {
        let block_break_phase = match env::var("ARROW_PROBE_BLOCK_BREAK_PHASE") {
            Ok(phase) if phase == "pre" => Some(EventPhase::PreCommit),
            Ok(phase) if phase == "post" => Some(EventPhase::PostCommit),
            Err(env::VarError::NotPresent) => Some(EventPhase::PreCommit),
            _ => None,
        };
        Self {
            joins: 0,
            kept: OrderedMap::default(),
            block_break_phase,
        }
    }
}

fn say(ctx: &mut PluginContext<'_>, player: PlayerRef, text: String) {
    ctx.send_message(player, ChatText::new(text).expect("probe texts are short"));
}

/// Only a valid explicitly configured coordinate selects a block.
fn cancel_position() -> Option<(i32, i32, i32)> {
    let value = match env::var("ARROW_PROBE_CANCEL_POS") {
        Ok(value) => value,
        Err(_) => return None,
    };
    let mut parts = value.split(',');
    let x = parts.next()?.trim().parse().ok()?;
    let y = parts.next()?.trim().parse().ok()?;
    let z = parts.next()?.trim().parse().ok()?;
    parts.next().is_none().then_some((x, y, z))
}

/// Append only the actual committed event payload, never a predicted pre-commit result.
fn observe_committed_break(event: &BlockBreakEvent) -> io::Result<()> {
    let Some(path) = env::var_os("ARROW_PROBE_LOG_PATH") else {
        return Ok(());
    };
    let uuid = u128::from_be_bytes(event.player.uuid());
    let line = format!(
        "BLOCK_BREAK_OBSERVED x={} y={} z={} player={:08x}-{:04x}-{:04x}-{:04x}-{:012x}\n",
        event.pos.x,
        event.pos.y,
        event.pos.z,
        uuid >> 96,
        (uuid >> 80) & 0xffff,
        (uuid >> 64) & 0xffff,
        (uuid >> 48) & 0xffff,
        uuid & 0xffff_ffff_ffff,
    );
    // Append mode prevents overwrites; a file lock serializes whole records across
    // cooperating probe writers. Drop releases the lock on success or failure.
    let mut file = OpenOptions::new()
        .read(true)
        .create(true)
        .append(true)
        .open(path)?;
    file.lock()?;
    file.write_all(line.as_bytes())?;
    file.flush()?;
    file.sync_data()
}

impl Probe {
    fn chat(&mut self, chat: &PlayerChat, ctx: &mut PluginContext<'_>) -> EventAction {
        let (verb, rest) = chat
            .message
            .as_str()
            .split_once(' ')
            .unwrap_or((chat.message.as_str(), ""));
        match verb {
            "say" => say(ctx, chat.player, format!("probe says {rest}")),
            "tp" => {
                let n: Vec<f64> = rest
                    .split(' ')
                    .map(|v| v.parse().expect("number"))
                    .collect();
                let to = Location::new(n[0], n[1], n[2], n[3] as f32, n[4] as f32);
                ctx.teleport(chat.player, to).expect("finite target");
                let seen = ctx
                    .get_player(chat.player.uuid())
                    .expect("the sender is online");
                say(
                    ctx,
                    chat.player,
                    format!(
                        "moved to {} {} {}",
                        seen.location.x, seen.location.y, seen.location.z
                    ),
                );
            }
            "where" => {
                let p = ctx
                    .get_player(chat.player.uuid())
                    .expect("the sender is online");
                let l = p.location;
                let line = format!(
                    "{} gen {} at {} {} {} {} {} ground {} got {} joins {}",
                    p.name,
                    p.player.generation(),
                    l.x,
                    l.y,
                    l.z,
                    l.yaw,
                    l.pitch,
                    p.on_ground,
                    p.messages_delivered,
                    self.joins
                );
                say(ctx, chat.player, line);
            }
            "hush" => {
                say(ctx, chat.player, "hushed".to_owned());
                return EventAction::Cancel;
            }
            "keep" => {
                self.kept.insert(chat.name.to_string(), chat.player);
                say(ctx, chat.player, "kept".to_owned());
            }
            "stale" => {
                let old = self.kept[chat.name.as_str()];
                ctx.teleport(old, Location::new(9.0, 99.0, 9.0, 0.0, 0.0))
                    .expect("finite target");
                say(ctx, old, "from the past".to_owned());
                say(ctx, chat.player, "after the past".to_owned());
            }
            "boom" => {
                say(ctx, chat.player, "never delivered".to_owned());
                panic!("probe was told to panic");
            }
            "flood" => {
                for i in 0..rest.parse().expect("count") {
                    say(ctx, chat.player, format!("flood {i}"));
                }
            }
            "nan" => {
                let refused = ctx
                    .teleport(chat.player, Location::new(f64::NAN, 0.0, 0.0, 0.0, 0.0))
                    .is_err();
                say(ctx, chat.player, format!("nan refused {refused}"));
            }
            _ => {}
        }
        EventAction::Continue
    }
}

impl PluginEntry for Probe {
    fn id(&self) -> &str {
        "probe"
    }

    fn on_event(&mut self, event: &HostEvent, ctx: &mut PluginContext<'_>) -> EventAction {
        match event {
            HostEvent::PlayerJoin(join) => {
                self.joins += 1;
                say(ctx, join.player, format!("welcome {}", join.name));
                EventAction::Continue
            }
            HostEvent::PlayerChat(chat) => self.chat(chat, ctx),
            _ => EventAction::Continue,
        }
    }

    fn event_policy(&self, event_opcode: u16) -> EventDispatchPolicy {
        if event_opcode == opcode::BLOCK_BREAK_EVENT
            && self.block_break_phase == Some(EventPhase::PostCommit)
        {
            return EventDispatchPolicy {
                phase: EventPhase::PostCommit,
                priority: EventPriority::Normal,
                ignore_cancelled: true,
            };
        }
        EventDispatchPolicy::default()
    }

    fn on_event_with_state(
        &mut self,
        event: &HostEvent,
        state: EventContextState,
        ctx: &mut PluginContext<'_>,
    ) -> EventAction {
        let HostEvent::BlockBreakEvent(break_event) = event else {
            return self.on_event(event, ctx);
        };
        // This instance is configured once; the two phases are tested in separate
        // server runs. An invalid phase never cancels or writes an observation.
        if self.block_break_phase != Some(state.phase) {
            return EventAction::Continue;
        }
        // The host must select the actual phase. A legacy or pre-commit callback
        // never writes a post-commit observation.
        match state.phase {
            EventPhase::PreCommit
                if cancel_position()
                    == Some((break_event.pos.x, break_event.pos.y, break_event.pos.z)) =>
            {
                EventAction::Cancel
            }
            EventPhase::PostCommit if !state.cancelled => {
                if let Err(error) = observe_committed_break(break_event) {
                    let _ = writeln!(
                        io::stderr().lock(),
                        "probe: block-break observation failed: {error}"
                    );
                }
                EventAction::Continue
            }
            _ => EventAction::Continue,
        }
    }

    fn export_state(&self) -> Vec<u8> {
        self.joins.to_le_bytes().to_vec()
    }

    fn import_state(&mut self, bytes: &[u8]) -> Result<(), String> {
        let bytes = bytes
            .try_into()
            .map_err(|_| format!("expected 8 bytes, got {}", bytes.len()))?;
        self.joins = u64::from_le_bytes(bytes);
        Ok(())
    }
}

arrow_sdk::export_native_plugin!(Probe);
