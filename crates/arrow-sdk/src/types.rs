//! Values that cross the ABI.

#![forbid(unsafe_code)]

use std::fmt;

/// Listener order within an event phase. Equal priorities retain plugin load order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum EventPriority {
    Lowest = 0,
    Low = 1,
    #[default]
    Normal = 2,
    High = 3,
    Highest = 4,
    Monitor = 5,
}

/// The owner boundary at which a listener is eligible to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum EventPhase {
    #[default]
    PreCommit = 0,
    PostCommit = 1,
    Monitor = 2,
}

/// Policy for one event opcode. Monitor priority always implies Monitor phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EventDispatchPolicy {
    pub priority: EventPriority,
    pub phase: EventPhase,
    pub ignore_cancelled: bool,
}

impl Default for EventDispatchPolicy {
    fn default() -> Self {
        Self {
            priority: EventPriority::Normal,
            phase: EventPhase::PreCommit,
            ignore_cancelled: false,
        }
    }
}

impl EventDispatchPolicy {
    /// Resolve the mandatory Monitor phase before the host sorts or invokes listeners.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        if self.priority == EventPriority::Monitor {
            self.phase = EventPhase::Monitor;
        }
        self
    }
}

/// The actual state seen by this callback, not a prediction of a later commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EventContextState {
    pub cancelled: bool,
    pub phase: EventPhase,
    pub priority: EventPriority,
}

/// One player session: the account UUID and the generation of the connection it was seen on.
///
/// The host refuses a reference whose generation is over, so a command can never reach a player who
/// left and came back. Get one from an event or from
/// [`PluginContext::get_player`](crate::PluginContext::get_player); a UUID alone is not enough:
///
/// ```compile_fail,E0451
/// let forged = arrow_sdk::PlayerRef { uuid: [0; 16], generation: 1 };
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlayerRef {
    uuid: [u8; 16],
    generation: u64,
}

impl PlayerRef {
    pub(crate) const fn new(uuid: [u8; 16], generation: u64) -> Self {
        Self { uuid, generation }
    }

    /// Host runtime only.
    #[cfg(feature = "host")]
    #[must_use]
    pub const fn from_host(uuid: [u8; 16], generation: u64) -> Self {
        Self::new(uuid, generation)
    }

    /// Account UUID, big-endian.
    #[must_use]
    pub const fn uuid(&self) -> [u8; 16] {
        self.uuid
    }

    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }
}

/// A position and view direction in the player's current world.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Location {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
}

impl Location {
    #[must_use]
    pub const fn new(x: f64, y: f64, z: f64, yaw: f32, pitch: f32) -> Self {
        Self {
            x,
            y,
            z,
            yaw,
            pitch,
        }
    }

    /// NaN and infinities cannot cross the ABI.
    #[must_use]
    pub fn is_finite(&self) -> bool {
        [self.x, self.y, self.z].iter().all(|v| v.is_finite())
            && self.yaw.is_finite()
            && self.pitch.is_finite()
    }
}

/// A string is longer than its ABI type allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextTooLong {
    pub bytes: usize,
    pub max: usize,
}

impl fmt::Display for TextTooLong {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "text is {} bytes, at most {} are allowed",
            self.bytes, self.max
        )
    }
}

impl std::error::Error for TextTooLong {}

macro_rules! bounded_text {
    ($(#[$doc:meta])* $name:ident, $max:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl $name {
            /// Longest accepted UTF-8 length.
            pub const MAX_BYTES: usize = $max;

            /// # Errors
            /// [`TextTooLong`] above [`Self::MAX_BYTES`]. Nothing is ever cut off silently.
            pub fn new(text: impl Into<String>) -> Result<Self, TextTooLong> {
                let text = text.into();
                if text.len() > Self::MAX_BYTES {
                    return Err(TextTooLong { bytes: text.len(), max: Self::MAX_BYTES });
                }
                Ok(Self(text))
            }

            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl core::str::FromStr for $name {
            type Err = TextTooLong;

            fn from_str(text: &str) -> Result<Self, TextTooLong> {
                Self::new(text)
            }
        }
    };
}

bounded_text!(
    /// Plain chat text, up to 4096 bytes of UTF-8.
    ChatText,
    4096
);
bounded_text!(
    /// A player's account name, up to 64 bytes of UTF-8.
    PlayerName,
    64
);

/// Wire values of the `u8` fields whose type alone does not say what they mean.
///
/// Plugins and the server read the same constants, so neither side spells a number out.
pub mod constants {
    /// `RequestServerLifecycleControl.action`.
    pub mod server_control_action {
        /// Stop the server.
        pub const STOP: u8 = 0;
        /// Stop the server and ask its supervisor to start it again.
        pub const RESTART: u8 = 1;
        /// Reload datapacks and server resources.
        pub const RELOAD: u8 = 2;
        /// Take back the pending request. Takes no delay.
        pub const WITHDRAW: u8 = 3;
        /// Highest accepted value.
        pub const MAX: u8 = WITHDRAW;
    }

    /// `ResolveCommandArgument.arg_kind`.
    pub mod command_arg_kind {
        /// One word without spaces.
        pub const WORD: u8 = 0;
        /// A 32-bit signed integer.
        pub const INTEGER: u8 = 1;
        /// A finite 64-bit float.
        pub const NUMBER: u8 = 2;
        /// `true` or `false`.
        pub const BOOLEAN: u8 = 3;
        /// A player name or selector.
        pub const PLAYER: u8 = 4;
        /// A block position, `~` allowed.
        pub const BLOCK_POS: u8 = 5;
        /// An item id.
        pub const ITEM: u8 = 6;
        /// An entity type id.
        pub const ENTITY_TYPE: u8 = 7;
        /// A block id.
        pub const BLOCK: u8 = 8;
        /// Highest accepted value.
        pub const MAX: u8 = BLOCK;
    }

    /// `RegisterItemRule.rule_kind`.
    pub mod item_rule_kind {
        /// Burns for `burn_ticks`.
        pub const FURNACE_FUEL: u8 = 0;
        /// Composts with `compost_chance`.
        pub const COMPOSTABLE: u8 = 1;
        /// Burns with `flammability` and `spread`.
        pub const FLAMMABLE: u8 = 2;
        /// Highest accepted value.
        pub const MAX: u8 = FLAMMABLE;
    }

    /// `InvokeHttpCapability.method`.
    pub mod http_method {
        /// Takes no body.
        pub const GET: u8 = 0;
        pub const POST: u8 = 1;
        pub const PUT: u8 = 2;
        pub const DELETE: u8 = 3;
        pub const PATCH: u8 = 4;
        /// Highest accepted value.
        pub const MAX: u8 = PATCH;
    }

    /// `ModeratePlayerAccess.action`.
    pub mod moderation_action {
        /// Disconnect with `reason`.
        pub const KICK: u8 = 0;
        /// Ban for `duration_seconds`, or for good when it is 0.
        pub const BAN: u8 = 1;
        /// Lift a ban.
        pub const UNBAN: u8 = 2;
        /// Set the operator level carried in `duration_seconds` (0 to 4).
        pub const SET_OP_LEVEL: u8 = 3;
        /// Highest accepted value.
        pub const MAX: u8 = SET_OP_LEVEL;
    }

    /// `SetPlayerPersonalEnvironment.weather_mode`.
    pub mod weather_mode {
        /// Follow the world again.
        pub const WORLD: u8 = 0;
        pub const CLEAR: u8 = 1;
        pub const RAIN: u8 = 2;
        pub const THUNDER: u8 = 3;
        /// Highest accepted value.
        pub const MAX: u8 = THUNDER;
    }

    /// `UpdateDisplayEntity.display_kind`.
    pub mod display_kind {
        /// The only kind that takes `text`.
        pub const TEXT: u8 = 0;
        pub const ITEM: u8 = 1;
        pub const BLOCK: u8 = 2;
        /// Highest accepted value.
        pub const MAX: u8 = BLOCK;
    }

    /// `UpdateDisplayEntity.billboard`.
    pub mod billboard_mode {
        pub const FIXED: u8 = 0;
        pub const VERTICAL: u8 = 1;
        pub const HORIZONTAL: u8 = 2;
        pub const CENTER: u8 = 3;
        /// Highest accepted value.
        pub const MAX: u8 = CENTER;
    }

    /// `SendClientDemoEffect.effect_kind`: the 26.3 `game_event` ids.
    pub mod demo_effect_kind {
        pub const NO_RESPAWN_BLOCK: u8 = 0;
        pub const BEGIN_RAINING: u8 = 1;
        pub const END_RAINING: u8 = 2;
        pub const CHANGE_GAME_MODE: u8 = 3;
        pub const WIN_GAME: u8 = 4;
        pub const DEMO_EVENT: u8 = 5;
        pub const ARROW_HIT_PLAYER: u8 = 6;
        pub const RAIN_LEVEL: u8 = 7;
        pub const THUNDER_LEVEL: u8 = 8;
        pub const PUFFERFISH_STING: u8 = 9;
        pub const ELDER_GUARDIAN: u8 = 10;
        pub const IMMEDIATE_RESPAWN: u8 = 11;
        pub const LIMITED_CRAFTING: u8 = 12;
        pub const WAIT_FOR_CHUNKS: u8 = 13;
        /// Highest accepted value.
        pub const MAX: u8 = WAIT_FOR_CHUNKS;
    }

    /// `SetItemDecoration.decoration_kind`.
    pub mod decoration_kind {
        /// `material_id` and `pattern_id`.
        pub const ARMOR_TRIM: u8 = 0;
        /// `pattern_id` and `color_id`, added on top.
        pub const BANNER_PATTERN: u8 = 1;
        /// Shape in `pattern_id`, `color_id` and `flight_duration`.
        pub const FIREWORK: u8 = 2;
        /// `pattern_id`.
        pub const POTTERY_PATTERN: u8 = 3;
        /// Highest accepted value.
        pub const MAX: u8 = POTTERY_PATTERN;
    }

    /// `ApplyWorldBlockBatch.mode`.
    pub mod block_batch_mode {
        /// Every cell.
        pub const REPLACE: u8 = 0;
        /// Only cells that hold air.
        pub const KEEP: u8 = 1;
        /// Only the outer shell.
        pub const OUTLINE: u8 = 2;
        /// Highest accepted value.
        pub const MAX: u8 = OUTLINE;
    }

    /// `RegisterCustomContent.content_kind`.
    pub mod custom_content_kind {
        pub const ITEM: u8 = 0;
        pub const BLOCK: u8 = 1;
        /// Has no stack: `max_stack` is 0.
        pub const ENTITY_TYPE: u8 = 2;
        /// Highest accepted value.
        pub const MAX: u8 = ENTITY_TYPE;
    }

    /// `WritePluginLog.level`.
    pub mod log_level {
        pub const ERROR: u8 = 0;
        pub const WARN: u8 = 1;
        pub const INFO: u8 = 2;
        pub const DEBUG: u8 = 3;
        pub const TRACE: u8 = 4;
        /// Highest accepted value.
        pub const MAX: u8 = TRACE;
    }

    /// `ScheduleAsyncCompute.work_kind`: the pool a ticket runs on. Any other value is a tag of the plugin's own and runs on the compute pool.
    pub mod work_kind {
        /// CPU work, on the compute pool.
        pub const COMPUTE: u8 = 0;
        /// Work that may block, on the background pool.
        pub const IO: u8 = 1;
    }

    /// `SubscribeTypedPacketObserve.direction`.
    pub mod packet_direction {
        pub const CLIENTBOUND: u8 = 0;
        pub const SERVERBOUND: u8 = 1;
        /// Highest accepted value.
        pub const MAX: u8 = SERVERBOUND;
    }

    /// `UpdateDataAttachment.target_kind`.
    pub mod attachment_target {
        pub const ENTITY: u8 = 0;
        pub const WORLD: u8 = 1;
        /// Highest accepted value.
        pub const MAX: u8 = WORLD;
    }

    /// `QueryHeightmapLight.heightmap_kind`.
    pub mod heightmap_kind {
        pub const WORLD_SURFACE: u8 = 0;
        pub const MOTION_BLOCKING: u8 = 1;
        pub const MOTION_BLOCKING_NO_LEAVES: u8 = 2;
        /// Highest accepted value.
        pub const MAX: u8 = MOTION_BLOCKING_NO_LEAVES;
    }

    /// `SetWorldPersistencePolicy.policy_mode`.
    pub mod world_policy_mode {
        /// Saved by the periodic checkpoint and at shutdown.
        pub const AUTOMATIC: u8 = 0;
        /// Saved at shutdown only.
        pub const ON_SHUTDOWN: u8 = 1;
        /// Saved only when a command asks for a checkpoint.
        pub const MANUAL: u8 = 2;
        /// Never saved.
        pub const NEVER: u8 = 3;
        /// Highest accepted value.
        pub const MAX: u8 = NEVER;
    }

    /// `PerformEntityAbility.ability_kind`.
    pub mod entity_ability {
        /// Leash to `holder_entity_id`.
        pub const LEASH: u8 = 0;
        pub const UNLEASH: u8 = 1;
        pub const SHEAR: u8 = 2;
        /// Pick up into a bucket.
        pub const BUCKET: u8 = 3;
        /// Dye the collar with `color_id`.
        pub const COLLAR: u8 = 4;
        /// Dye the entity with `color_id`.
        pub const DYE: u8 = 5;
        /// Tame for `holder_entity_id`.
        pub const TAME: u8 = 6;
        pub const SADDLE: u8 = 7;
        /// Highest accepted value.
        pub const MAX: u8 = SADDLE;
    }

    /// `ControlRaidBoss.boss_kind`.
    pub mod boss_kind {
        pub const RAID: u8 = 0;
        pub const WITHER: u8 = 1;
        pub const ENDER_DRAGON: u8 = 2;
        /// Highest accepted value.
        pub const MAX: u8 = ENDER_DRAGON;
    }

    /// `ControlRaidBoss.action`.
    pub mod boss_action {
        /// Start the raid or summon the boss.
        pub const START: u8 = 0;
        /// End it and remove what it summoned.
        pub const STOP: u8 = 1;
        /// Next raid wave or boss phase.
        pub const ADVANCE: u8 = 2;
        /// Only change `bad_omen_level`.
        pub const SET_LEVEL: u8 = 3;
        /// Highest accepted value.
        pub const MAX: u8 = SET_LEVEL;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_bounded_in_bytes_not_characters() {
        assert_eq!(
            ChatText::new("가".repeat(1365)).unwrap().as_str().len(),
            4095
        );
        assert_eq!(
            ChatText::new("가".repeat(1366)),
            Err(TextTooLong {
                bytes: 4098,
                max: 4096
            })
        );
        assert_eq!(
            PlayerName::new("a".repeat(65)),
            Err(TextTooLong { bytes: 65, max: 64 })
        );
    }

    /// These numbers are part of the ABI: changing one breaks every compiled plugin.
    #[test]
    fn wire_constants_are_frozen() {
        use super::constants::*;
        assert_eq!(
            (server_control_action::STOP, server_control_action::WITHDRAW),
            (0, 3)
        );
        assert_eq!((command_arg_kind::WORD, command_arg_kind::BLOCK), (0, 8));
        assert_eq!((http_method::GET, http_method::PATCH), (0, 4));
        assert_eq!(
            (moderation_action::KICK, moderation_action::SET_OP_LEVEL),
            (0, 3)
        );
        assert_eq!(
            (demo_effect_kind::RAIN_LEVEL, demo_effect_kind::MAX),
            (7, 13)
        );
        assert_eq!((log_level::ERROR, log_level::TRACE), (0, 4));
        assert_eq!((work_kind::COMPUTE, work_kind::IO), (0, 1));
    }
}
