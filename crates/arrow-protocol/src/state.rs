//! Protocol version constants and connection state machine definitions
//! targeting unmodified Minecraft Java Edition 26.3.

/// Minecraft Java Edition 26.3 network protocol version.
pub const PROTOCOL_VERSION: i32 = 777;

/// Minecraft Java Edition 26.3 world/NBT data version.
pub const DATA_VERSION: i32 = 5023;

/// Target Minecraft Java Edition display version string.
pub const MINECRAFT_VERSION: &str = "26.3";

/// Minecraft Java Edition 26.3 resource pack format string.
pub const RESOURCE_PACK_FORMAT: &str = "97.1";

/// Minecraft Java Edition 26.3 data pack format string.
pub const DATAPACK_FORMAT: &str = "121.0";

/// Connection protocol phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProtocolState {
    Handshake,
    Status,
    Login,
    Configuration,
    Play,
}

impl ProtocolState {
    /// Returns the phase key used in official `generated/reports/packets.json`.
    #[inline]
    pub const fn as_report_key(self) -> &'static str {
        match self {
            Self::Handshake => "handshake",
            Self::Status => "status",
            Self::Login => "login",
            Self::Configuration => "configuration",
            Self::Play => "play",
        }
    }
}

/// Direction of a protocol packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PacketDirection {
    /// Client -> Server (C2S).
    Serverbound,
    /// Server -> Client (S2C).
    Clientbound,
}

impl PacketDirection {
    /// Returns the direction key used in official `generated/reports/packets.json`.
    #[inline]
    pub const fn as_report_key(self) -> &'static str {
        match self {
            Self::Serverbound => "serverbound",
            Self::Clientbound => "clientbound",
        }
    }
}
