//! Clean-room Minecraft Java Edition 26.3 (Protocol 777) wire protocol crate for Arrow.
//!
//! # Architecture
//! - [`state`]: Protocol version constants (`PROTOCOL_VERSION = 777`, `DATA_VERSION = 5023`,
//!   `RESOURCE_PACK_FORMAT = "97.1"`, `DATAPACK_FORMAT = "121.0"`) and [`ProtocolState`].
//! - [`generated`]: Build-time generated packet IDs, registry IDs, and block-state lookup
//!   helpers from official `generated/reports/{packets,registries,blocks}.json` (with
//!   calibrated 26.3 fallback constants when reports have not yet been generated).
//! - [`types`]: Zero-copy / `BytesMut`-friendly wire codecs (VarInt, VarLong, Prefixed String,
//!   Identifier, UUID, BitSet, BlockPos, Angle, Vec3/DVec3/Quat) and [`ProtocolError`].
//! - [`nbt`]: Network NBT (nameless root tag) and Named-Root NBT codecs.
//! - [`framing`]: Packet framing, pluggable zlib [`Compressor`], uncompressed fast-path,
//!   zero-copy [`EncodedPacket`] (`Bytes`), and zero-allocation AES-128-CFB8 [`StreamCipher`].
//! - [`packets`]: Handshake, Status, Login, Configuration (incl. 26.3 custom biome NBT & dialogs),
//!   Play (incl. full `LevelChunkWithLight` builder, chat/commands, dialogs, HUD/audio/particles,
//!   multiplayer/entity updates, inventory/DataComponentPatch, extended Play packets),
//!   and high-performance Display Entity delta + pre-baked metadata codecs.

#![forbid(unsafe_code)]

pub mod framing;
pub mod generated;
pub mod nbt;
pub mod packet_catalog_c2s_play;
pub mod packet_catalog_phase;
pub mod packet_catalog_s2c_a;
pub mod packet_catalog_s2c_b;
pub mod packet_catalog_s2c_c;
pub mod packets;
pub mod state;
pub mod types;

/// Verifies all 260 Minecraft 26.3 (Protocol 777) packet IDs and phase bindings across
/// Handshake(1), Status(4), Login(11), Configuration(31), Play C2S(69), and Play S2C(144).
pub fn verify_all_260_packets() -> Result<usize, String> {
    let phase = packet_catalog_phase::verify_all_phase_packet_ids()?;
    let c2s = packet_catalog_c2s_play::verify_all_play_c2s_ids()?;
    let s2c_a = packet_catalog_s2c_a::verify_play_s2c_group_a()?;
    let s2c_b = packet_catalog_s2c_b::verify_play_s2c_group_b()?;
    let s2c_c = packet_catalog_s2c_c::verify_play_s2c_group_c()?;
    let total = phase + c2s + s2c_a + s2c_b + s2c_c;
    if total != 260 {
        return Err(format!("expected 260 MC 26.3 packets, verified {total}"));
    }
    Ok(total)
}

pub use framing::{
    Compressor, EncodedPacket, Flate2Compressor, PacketDecryptor, PacketEncryptor, PacketFramer,
    PacketMeta, RawPacket, ReusableFramer, StreamCipher, TaggedPacket,
};
pub use nbt::{NbtCompound, NbtTag};
pub use packets::{ClientboundPacket, DecodedServerbound, ServerboundPacket, decode_serverbound};
pub use state::{
    DATA_VERSION, DATAPACK_FORMAT, MINECRAFT_VERSION, PROTOCOL_VERSION, PacketDirection,
    ProtocolState, RESOURCE_PACK_FORMAT,
};
pub use types::{
    Angle, BitSet, BlockPos, FixedBitSet, Identifier, PacketReader, PacketWriter, ProtocolError,
    ProtocolResult, offline_player_uuid, read_lp_vec3, read_optional_varint, write_lp_vec3,
    write_optional_varint,
};

#[cfg(test)]
mod tests;
