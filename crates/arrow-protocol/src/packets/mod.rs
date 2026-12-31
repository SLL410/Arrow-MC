//! Typed Minecraft 26.3 clientbound and serverbound packets across all protocol phases.

pub mod chat_commands;
pub mod chunk;
pub mod config;
pub mod config_ext;
pub mod dialog;
pub mod display;
pub mod handshake;
pub mod hud_audio;
pub mod inventory;
pub mod login;
pub mod login_ext;
pub mod play_ext;
pub mod multiplayer;
pub mod nested_codecs_verified_a;
pub mod nested_codecs_verified_b;
pub mod play;
pub mod play_c2s_blocks_books;
pub mod play_c2s_inventory_recipe;
pub mod play_c2s_session_chat;
pub mod play_c2s_world_vehicles;
pub mod play_s2c_chat_screens;
pub mod play_s2c_combat_effects;
pub mod play_s2c_common_links;
pub mod play_s2c_debug_test;
pub mod play_s2c_entities_motion;
pub mod play_s2c_items_trade_map;
pub mod play_s2c_recipes_tags;
pub mod play_s2c_scoreboard_border;
pub mod play_s2c_world_blocks;
pub mod status;
pub mod vanilla_play;

use bytes::{Bytes, BytesMut};

use crate::state::ProtocolState;
use crate::types::{PacketReader, ProtocolResult};

/// Trait implemented by all Server -> Client (S2C) packets.
pub trait ClientboundPacket {
    const STATE: ProtocolState;
    const PACKET_ID: i32;

    /// Encodes the packet body (excluding frame length and packet ID) into `buf`.
    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()>;
}

/// Trait implemented by all Client -> Server (C2S) packets.
pub trait ServerboundPacket: Sized {
    const STATE: ProtocolState;
    const PACKET_ID: i32;

    /// Decodes the packet body (excluding frame length and packet ID) from `reader`.
    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self>;
}

/// Unified decoded serverbound packet across any protocol phase, with graceful
/// unknown-packet skip (`Unknown`) so unrecognized C2S packets never crash or
/// desynchronize a connection.
#[derive(Debug, Clone, PartialEq)]
pub enum DecodedServerbound {
    Handshake(handshake::HandshakeServerbound),
    Status(status::StatusServerbound),
    Login(login::LoginServerbound),
    Configuration(config::ConfigServerbound),
    Play(play::PlayServerbound),
}

/// Decodes an incoming raw serverbound packet according to the current `ProtocolState`.
///
/// Unrecognized packet IDs in any phase return the phase's `Unknown { id, payload }`
/// variant cleanly rather than an error.
pub fn decode_serverbound(
    state: ProtocolState,
    packet_id: i32,
    payload: Bytes,
) -> ProtocolResult<DecodedServerbound> {
    match state {
        ProtocolState::Handshake => Ok(DecodedServerbound::Handshake(
            handshake::HandshakeServerbound::decode(packet_id, payload)?,
        )),
        ProtocolState::Status => Ok(DecodedServerbound::Status(
            status::StatusServerbound::decode(packet_id, payload)?,
        )),
        ProtocolState::Login => Ok(DecodedServerbound::Login(
            login::LoginServerbound::decode(packet_id, payload)?,
        )),
        ProtocolState::Configuration => Ok(DecodedServerbound::Configuration(
            config::ConfigServerbound::decode(packet_id, payload)?,
        )),
        ProtocolState::Play => Ok(DecodedServerbound::Play(play::PlayServerbound::decode(
            packet_id, payload,
        )?)),
    }
}
