//! A native plugin that obeys chat, used by the runtime's loader tests.
//!
//! `say <text>`, `tp <x> <y> <z> <yaw> <pitch>`, `where`, `hush` (cancel), `keep`, `stale`, `boom`
//! (panic after queueing), `flood <n>`, `nan`.

use arrow_sdk::{
    ChatText, EventAction, HostEvent, Location, OrderedMap, PlayerChat, PlayerRef, PluginContext, PluginEntry,
};

#[derive(Default)]
pub struct Probe {
    joins: u64,
    kept: OrderedMap<String, PlayerRef>,
}

fn say(ctx: &mut PluginContext<'_>, player: PlayerRef, text: String) {
    ctx.send_message(player, ChatText::new(text).expect("probe texts are short"));
}

impl Probe {
    fn chat(&mut self, chat: &PlayerChat, ctx: &mut PluginContext<'_>) -> EventAction {
        let (verb, rest) = chat.message.as_str().split_once(' ').unwrap_or((chat.message.as_str(), ""));
        match verb {
            "say" => say(ctx, chat.player, format!("probe says {rest}")),
            "tp" => {
                let n: Vec<f64> = rest.split(' ').map(|v| v.parse().expect("number")).collect();
                let to = Location::new(n[0], n[1], n[2], n[3] as f32, n[4] as f32);
                ctx.teleport(chat.player, to).expect("finite target");
                let seen = ctx.get_player(chat.player.uuid()).expect("the sender is online");
                say(ctx, chat.player, format!("moved to {} {} {}", seen.location.x, seen.location.y, seen.location.z));
            }
            "where" => {
                let p = ctx.get_player(chat.player.uuid()).expect("the sender is online");
                let l = p.location;
                let line = format!(
                    "{} gen {} at {} {} {} {} {} ground {} got {} joins {}",
                    p.name, p.player.generation(), l.x, l.y, l.z, l.yaw, l.pitch, p.on_ground, p.messages_delivered, self.joins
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
                ctx.teleport(old, Location::new(9.0, 99.0, 9.0, 0.0, 0.0)).expect("finite target");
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
                let refused = ctx.teleport(chat.player, Location::new(f64::NAN, 0.0, 0.0, 0.0, 0.0)).is_err();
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

    fn export_state(&self) -> Vec<u8> {
        self.joins.to_le_bytes().to_vec()
    }

    fn import_state(&mut self, bytes: &[u8]) -> Result<(), String> {
        let bytes = bytes.try_into().map_err(|_| format!("expected 8 bytes, got {}", bytes.len()))?;
        self.joins = u64::from_le_bytes(bytes);
        Ok(())
    }
}

arrow_sdk::export_native_plugin!(Probe);
