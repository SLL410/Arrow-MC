#![forbid(unsafe_code)]

//! Protocol 777 Play C2S/S2C additions. Packet IDs and explicit field
//! order follow the current task's supplied generated report (not an
//! independent 26.3 verification). The primitive/packet trait spellings
//! follow the supplied earlier play.rs excerpt: ClientboundPacket::encode
//! takes BytesMut, PacketReader reads payload cursor, state = Play.
//! VERIFY(26.3): build against current generated IDs and Reader/Writer
//! definitions before registration. No compilation or test run performed.
//! Existing SetHealth/EntityEvent/CommandSuggestion codecs, if already
//! registered, must be reused or replaced, not registered twice.

use crate::generated::packet_ids::play;
use crate::packets::multiplayer::GameMode as ProtoGameMode;
use crate::packets::{ClientboundPacket, ServerboundPacket};
use crate::state::ProtocolState;
use crate::types::{PacketReader, PacketWriter, ProtocolError, ProtocolResult};
use bytes::BytesMut;

fn bad(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn end(r: &PacketReader<'_>, packet_id: i32) -> ProtocolResult<()> {
    let remaining = r.remaining();
    if remaining != 0 {
        return Err(ProtocolError::TrailingBytes {
            packet_id,
            remaining,
        });
    }
    Ok(())
}
fn finite(value: f32, kind: &'static str) -> ProtocolResult<()> {
    if !value.is_finite() {
        return Err(bad(kind, -1));
    }
    Ok(())
}
fn nonnegative(v: i32, kind: &'static str) -> ProtocolResult<i32> {
    if v < 0 { Err(bad(kind, v)) } else { Ok(v) }
}
fn mode(v: i32) -> ProtocolResult<ProtoGameMode> {
    match v {
        0 => Ok(ProtoGameMode::Survival),
        1 => Ok(ProtoGameMode::Creative),
        2 => Ok(ProtoGameMode::Adventure),
        3 => Ok(ProtoGameMode::Spectator),
        _ => Err(bad("GameMode", v)),
    }
}
fn mode_id(v: ProtoGameMode) -> i32 {
    match v {
        ProtoGameMode::Survival => 0,
        ProtoGameMode::Creative => 1,
        ProtoGameMode::Adventure => 2,
        ProtoGameMode::Spectator => 3,
    }
}

/// Request, not authority to choose a server mode. Native command handler
/// must verify the authenticated player's current permission (normally
/// level >=2) and commit the mode before broadcasting anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangeGameModeC2S {
    pub mode: ProtoGameMode,
}
impl ChangeGameModeC2S {
    pub const PACKET_ID: i32 = play::serverbound::CHANGE_GAME_MODE;
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            mode: mode(r.read_varint()?)?,
        })
    }
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_varint(mode_id(self.mode));
        Ok(())
    }
}
impl ServerboundPacket for ChangeGameModeC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CHANGE_GAME_MODE;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = Self::decode_body(r)?;
        end(r, Self::PACKET_ID)?;
        Ok(p)
    }
}

#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientCommandAction {
    PerformRespawn = 0,
    RequestStats = 1,
}
impl ClientCommandAction {
    fn from_id(v: i32) -> ProtocolResult<Self> {
        match v {
            0 => Ok(Self::PerformRespawn),
            1 => Ok(Self::RequestStats),
            _ => Err(bad("ClientCommandAction", v)),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientCommandC2S {
    pub action: ClientCommandAction,
}
impl ClientCommandC2S {
    pub const PACKET_ID: i32 = play::serverbound::CLIENT_COMMAND;
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            action: ClientCommandAction::from_id(r.read_varint()?)?,
        })
    }
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_varint(self.action as i32);
        Ok(())
    }
}
impl ServerboundPacket for ClientCommandC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CLIENT_COMMAND;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = Self::decode_body(r)?;
        end(r, Self::PACKET_ID)?;
        Ok(p)
    }
}

/// Only bit 1 is a defined C2S request flag. Never accept client-controlled
/// allow_flight, invulnerable, instant-build or speeds. Preserve raw byte
/// in the codec, and interpret ONLY 0x02 in the authority handler; optional
/// strict validation rejects reserved bits before native application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerAbilitiesC2S {
    pub flags: u8,
}
impl PlayerAbilitiesC2S {
    pub const PACKET_ID: i32 = play::serverbound::PLAYER_ABILITIES;
    pub const FLYING: u8 = 0x02;
    pub const fn new(flying: bool) -> Self {
        Self {
            flags: if flying { Self::FLYING } else { 0 },
        }
    }
    pub const fn is_flying(&self) -> bool {
        self.flags & Self::FLYING != 0
    }
    pub const fn reserved_bits(&self) -> u8 {
        self.flags & !Self::FLYING
    }
    pub fn validate_request(&self) -> ProtocolResult<()> {
        if self.reserved_bits() != 0 {
            return Err(bad(
                "C2S PlayerAbilities reserved bits",
                i32::from(self.flags),
            ));
        }
        Ok(())
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            flags: r.read_u8()?,
        })
    }
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_u8(self.flags);
        Ok(())
    }
}
impl ServerboundPacket for PlayerAbilitiesC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::PLAYER_ABILITIES;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = Self::decode_body(r)?;
        end(r, Self::PACKET_ID)?;
        Ok(p)
    }
}

#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerCommandAction {
    StartSprinting = 0,
    StopSprinting = 1,
    StopSleeping = 2,
    StartRidingJump = 3,
    StopRidingJump = 4,
    OpenInventory = 5,
    StartFallFlying = 6,
}
impl PlayerCommandAction {
    pub fn from_id(v: i32) -> ProtocolResult<Self> {
        match v {
            0 => Ok(Self::StartSprinting),
            1 => Ok(Self::StopSprinting),
            2 => Ok(Self::StopSleeping),
            3 => Ok(Self::StartRidingJump),
            4 => Ok(Self::StopRidingJump),
            5 => Ok(Self::OpenInventory),
            6 => Ok(Self::StartFallFlying),
            _ => Err(bad("PlayerCommandAction", v)),
        }
    }
}
/// 26.3 sneaking comes from PlayerInput bit 5, not this action enum.
/// entity_id must match the authenticated sender's current wire EntityId.
/// data is preserved (e.g. riding jump strength); native game validates
/// action preconditions and strength before any state transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerCommandC2S {
    pub entity_id: i32,
    pub action: PlayerCommandAction,
    pub data: i32,
}
impl PlayerCommandC2S {
    pub const PACKET_ID: i32 = play::serverbound::PLAYER_COMMAND;
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            entity_id: nonnegative(r.read_varint()?, "PlayerCommand entity ID")?,
            action: PlayerCommandAction::from_id(r.read_varint()?)?,
            data: r.read_varint()?,
        })
    }
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        nonnegative(self.entity_id, "PlayerCommand entity ID")?;
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.entity_id);
        w.write_varint(self.action as i32);
        w.write_varint(self.data);
        Ok(())
    }
}
impl ServerboundPacket for PlayerCommandC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::PLAYER_COMMAND;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = Self::decode_body(r)?;
        end(r, Self::PACKET_ID)?;
        Ok(p)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwingC2S {
    pub hand: u8,
}
impl SwingC2S {
    // No guessed literal: use the exact target's generated SWING constant.
    // If an older report omitted it, regenerate from authoritative 26.3
    // report instead of aliasing a neighboring packet.
    pub const PACKET_ID: i32 = play::serverbound::PUNCH;
    pub const fn offhand(&self) -> bool {
        self.hand == 1
    }
    pub fn decode_body(_r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        // Verified via 26.3.jar `javap -c ServerboundPunchPacket`:
        // `minecraft:punch` (ID 46) uses `StreamCodec.unit(INSTANCE)` (0-byte unit payload).
        Ok(Self { hand: 0 })
    }
    pub fn encode_body(&self, _buf: &mut BytesMut) -> ProtocolResult<()> {
        if self.hand > 1 {
            return Err(bad("SwingHand", i32::from(self.hand)));
        }
        Ok(())
    }
}
impl ServerboundPacket for SwingC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::PUNCH;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = Self::decode_body(r)?;
        end(r, Self::PACKET_ID)?;
        Ok(p)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityEventS2C {
    pub entity_id: i32,
    pub event_id: u8,
}
impl EntityEventS2C {
    pub const PACKET_ID: i32 = play::clientbound::ENTITY_EVENT;
    /// Client presentation of current authorized permission level only. It
    /// does not grant permission on the server. Fixed-width big-endian
    /// entity_id (not VarInt), followed by one byte.
    pub const fn op_permission_level(entity_id: i32, level: u8) -> Self {
        Self {
            entity_id,
            event_id: 24 + if level > 4 { 4 } else { level },
        }
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            entity_id: r.read_i32()?,
            event_id: r.read_i8()? as u8,
        })
    }
}
impl ClientboundPacket for EntityEventS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::ENTITY_EVENT;
    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_i32(self.entity_id);
        w.write_i8(self.event_id as i8);
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SetHealthS2C {
    pub health: f32,
    pub food: i32,
    pub saturation: f32,
}
impl SetHealthS2C {
    pub const PACKET_ID: i32 = play::clientbound::SET_HEALTH;
    fn validate(&self) -> ProtocolResult<()> {
        finite(self.health, "health")?;
        finite(self.saturation, "saturation")?;
        if self.food < 0 {
            return Err(bad("food", self.food));
        }
        Ok(())
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let v = Self {
            health: r.read_f32()?,
            food: r.read_varint()?,
            saturation: r.read_f32()?,
        };
        v.validate()?;
        Ok(v)
    }
}
impl ClientboundPacket for SetHealthS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_HEALTH;
    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.validate()?;
        let mut w = PacketWriter::new(buf);
        w.write_f32(self.health);
        w.write_varint(self.food);
        w.write_f32(self.saturation);
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SetExperienceS2C {
    pub experience_progress: f32,
    pub experience_level: i32,
    pub total_experience: i32,
}
impl SetExperienceS2C {
    pub const PACKET_ID: i32 = play::clientbound::SET_EXPERIENCE;
    fn validate(&self) -> ProtocolResult<()> {
        finite(self.experience_progress, "experience progress")?;
        if !(0.0..=1.0).contains(&self.experience_progress) {
            return Err(bad("experience progress", -1));
        }
        nonnegative(self.experience_level, "experience level")?;
        nonnegative(self.total_experience, "total experience")?;
        Ok(())
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        // Verified against mc263.jar ClientboundSetExperiencePacket:
        // progress (f32), experienceLevel (VarInt), totalExperience (VarInt).
        let v = Self {
            experience_progress: r.read_f32()?,
            experience_level: r.read_varint()?,
            total_experience: r.read_varint()?,
        };
        v.validate()?;
        Ok(v)
    }
}
impl ClientboundPacket for SetExperienceS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_EXPERIENCE;
    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.validate()?;
        let mut w = PacketWriter::new(buf);
        w.write_f32(self.experience_progress);
        w.write_varint(self.experience_level);
        w.write_varint(self.total_experience);
        Ok(())
    }
}

// ---------------------------------------------------------------------
// The other IDs listed in the task. Reuse existing registered
// chat_commands::CommandSuggestion / canonical inventory codec if present.
// ---------------------------------------------------------------------

const MAX_COMMAND_CHARS: usize = 32_500;
fn read_string(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<String> {
    let n = r.read_varint()?;
    if n < 0 {
        return Err(ProtocolError::NegativeLength(n));
    }
    let n = n as usize;
    let max_bytes = max.saturating_mul(3);
    if n > max_bytes {
        return Err(ProtocolError::StringTooLong {
            len: n,
            max: max_bytes,
            max_chars: max,
        });
    }
    if r.remaining() < n {
        return Err(ProtocolError::UnexpectedEof {
            needed: n,
            remaining: r.remaining(),
        });
    }
    let mut b = Vec::with_capacity(n);
    for _ in 0..n {
        b.push(r.read_u8()?);
    }
    let s = std::str::from_utf8(&b)?;
    let units = s.encode_utf16().count();
    if units > max {
        return Err(ProtocolError::StringTooLong {
            len: units,
            max,
            max_chars: max,
        });
    }
    Ok(s.to_owned())
}
fn put_string(w: &mut PacketWriter<'_>, s: &str, max: usize) -> ProtocolResult<()> {
    let units = s.encode_utf16().count();
    if units > max {
        return Err(ProtocolError::StringTooLong {
            len: units,
            max,
            max_chars: max,
        });
    }
    let max_bytes = max.saturating_mul(3);
    if s.len() > max_bytes {
        return Err(ProtocolError::StringTooLong {
            len: s.len(),
            max: max_bytes,
            max_chars: max,
        });
    }
    w.write_varint(s.len() as i32);
    for &b in s.as_bytes() {
        w.write_u8(b);
    }
    Ok(())
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSuggestionC2S {
    pub id: i32,
    pub command: String,
}
impl CommandSuggestionC2S {
    pub const PACKET_ID: i32 = play::serverbound::COMMAND_SUGGESTION;
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            id: r.read_varint()?,
            command: read_string(r, MAX_COMMAND_CHARS)?,
        })
    }
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        let mut w = PacketWriter::new(&mut tmp);
        w.write_varint(self.id);
        put_string(&mut w, &self.command, MAX_COMMAND_CHARS)?;
        buf.extend_from_slice(&tmp);
        Ok(())
    }
}
impl ServerboundPacket for CommandSuggestionC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::COMMAND_SUGGESTION;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = Self::decode_body(r)?;
        end(r, Self::PACKET_ID)?;
        Ok(p)
    }
}

/// Canonical 26.3 slot/component patch codec adapter. The task specifies
/// "Raw/ItemStack" but doesn't supply its precise type or registry-aware
/// codec signature. Do NOT infer/skip raw slot bytes or add a length prefix.
pub trait CreativeSlotWire {
    type Stack;
    fn decode_slot(&self, r: &mut PacketReader<'_>) -> ProtocolResult<Self::Stack>;
    fn encode_slot(&self, w: &mut PacketWriter<'_>, stack: &Self::Stack) -> ProtocolResult<()>;
}
#[derive(Debug, Clone, PartialEq)]
pub struct SetCreativeModeSlotC2S<S = crate::packets::inventory::ItemStack> {
    pub slot_num: i16,
    pub item_stack: S,
}
impl<S> SetCreativeModeSlotC2S<S> {
    pub const PACKET_ID: i32 = play::serverbound::SET_CREATIVE_MODE_SLOT;
    pub fn decode_with<C: CreativeSlotWire<Stack = S>>(
        r: &mut PacketReader<'_>,
        codec: &C,
    ) -> ProtocolResult<Self> {
        let slot_num = r.read_i16()?;
        let item_stack = codec.decode_slot(r)?;
        end(r, Self::PACKET_ID)?;
        Ok(Self {
            slot_num,
            item_stack,
        })
    }
    pub fn encode_with<C: CreativeSlotWire<Stack = S>>(
        &self,
        buf: &mut BytesMut,
        codec: &C,
    ) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        let mut w = PacketWriter::new(&mut tmp);
        w.write_i16(self.slot_num);
        codec.encode_slot(&mut w, &self.item_stack)?;
        buf.extend_from_slice(&tmp);
        Ok(())
    }
}
impl ServerboundPacket for SetCreativeModeSlotC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::SET_CREATIVE_MODE_SLOT;

    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let slot_num = r.read_i16()?;
        let item_stack = crate::packets::inventory::ItemStack::read(r)?;
        end(r, play::serverbound::SET_CREATIVE_MODE_SLOT)?;
        Ok(Self {
            slot_num,
            item_stack,
        })
    }
}
// Dispatcher uses decode_with(actual target registry slot codec). The
// handler rechecks native Creative mode, allowed slots (-1 drop only if
// permitted, otherwise current native slot mapping), component/count
// policy, connection/session and inventory revision. Decode != permission.

#[cfg(test)]
mod tests {
    use super::*;
    fn c2s_rt<T: ServerboundPacket + PartialEq + std::fmt::Debug>(
        value: T,
        encode: impl FnOnce(&T, &mut BytesMut) -> ProtocolResult<()>,
    ) {
        let mut b = BytesMut::new();
        encode(&value, &mut b).unwrap();
        let decoded = T::decode(&mut PacketReader::new(&b)).unwrap();
        assert_eq!(decoded, value);
        b.extend_from_slice(&[0]);
        assert!(T::decode(&mut PacketReader::new(&b)).is_err());
    }
    fn s2c_rt<T: ClientboundPacket + PartialEq + std::fmt::Debug>(
        value: T,
        decode: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<T>,
    ) {
        let mut b = BytesMut::new();
        value.encode(&mut b).unwrap();
        let mut r = PacketReader::new(&b);
        let got = decode(&mut r).unwrap();
        end(&r, T::PACKET_ID).unwrap();
        assert_eq!(got, value);
    }
    #[test]
    fn supplied_report_ids() {
        assert_eq!(ChangeGameModeC2S::PACKET_ID, 5);
        assert_eq!(ClientCommandC2S::PACKET_ID, 12);
        assert_eq!(CommandSuggestionC2S::PACKET_ID, 15);
        assert_eq!(PlayerAbilitiesC2S::PACKET_ID, 40);
        assert_eq!(PlayerCommandC2S::PACKET_ID, 42);
        assert_eq!(SetCreativeModeSlotC2S::<()>::PACKET_ID, 57);
        assert_eq!(EntityEventS2C::PACKET_ID, 34);
        assert_eq!(SetHealthS2C::PACKET_ID, 106);
        assert_eq!(SetExperienceS2C::PACKET_ID, 105);
        assert_eq!(SwingC2S::PACKET_ID, play::serverbound::PUNCH);
    }
    #[test]
    fn game_mode_actions_and_invalid() {
        for mode in [
            ProtoGameMode::Survival,
            ProtoGameMode::Creative,
            ProtoGameMode::Adventure,
            ProtoGameMode::Spectator,
        ] {
            c2s_rt(ChangeGameModeC2S { mode }, ChangeGameModeC2S::encode_body);
        }
        assert!(ChangeGameModeC2S::decode(&mut PacketReader::new(&[4])).is_err());
        for action in [
            ClientCommandAction::PerformRespawn,
            ClientCommandAction::RequestStats,
        ] {
            c2s_rt(ClientCommandC2S { action }, ClientCommandC2S::encode_body);
        }
        assert!(ClientCommandC2S::decode(&mut PacketReader::new(&[2])).is_err());
    }
    #[test]
    fn player_command_all_actions_and_varint_data() {
        for n in 0..7 {
            c2s_rt(
                PlayerCommandC2S {
                    entity_id: 300,
                    action: PlayerCommandAction::from_id(n).unwrap(),
                    data: 100,
                },
                PlayerCommandC2S::encode_body,
            );
        }
        let mut b = BytesMut::new();
        PlayerCommandC2S {
            entity_id: 300,
            action: PlayerCommandAction::StartFallFlying,
            data: 0,
        }
        .encode_body(&mut b)
        .unwrap();
        assert_eq!(&b[..], &[0xac, 2, 6, 0]);
        assert!(PlayerCommandC2S::decode(&mut PacketReader::new(&[1, 7, 0])).is_err());
        assert!(PlayerCommandC2S::decode(&mut PacketReader::new(&[1, 1])).is_err());
    }
    #[test]
    fn abilities_and_swing() {
        for flying in [false, true] {
            let p = PlayerAbilitiesC2S::new(flying);
            assert_eq!(p.is_flying(), flying);
            c2s_rt(p, PlayerAbilitiesC2S::encode_body);
        }
        let spoof = PlayerAbilitiesC2S { flags: 0x0d };
        assert!(!spoof.is_flying());
        assert!(spoof.validate_request().is_err());
        c2s_rt(SwingC2S { hand: 0 }, SwingC2S::encode_body);
        assert_eq!(
            SwingC2S::decode(&mut PacketReader::new(&[])).unwrap(),
            SwingC2S { hand: 0 }
        );
        assert!(SwingC2S::decode(&mut PacketReader::new(&[0])).is_err());
        assert!(SwingC2S::decode(&mut PacketReader::new(&[2])).is_err());
    }
    #[test]
    fn entity_event_op_level_fixed_width_and_roundtrip() {
        for level in 0..=8 {
            let value = EntityEventS2C::op_permission_level(0x0102_0304, level);
            let mut b = BytesMut::new();
            value.encode(&mut b).unwrap();
            assert_eq!(&b[..], &[1, 2, 3, 4, 24 + level.min(4)]);
            s2c_rt(value, EntityEventS2C::decode_body);
        }
    }
    #[test]
    fn health_and_experience_order() {
        let health = SetHealthS2C {
            health: 20.,
            food: 20,
            saturation: 5.,
        };
        s2c_rt(health, SetHealthS2C::decode_body);
        let xp = SetExperienceS2C {
            experience_progress: 0.25,
            experience_level: 7,
            total_experience: 300,
        };
        s2c_rt(xp, SetExperienceS2C::decode_body);
        let mut b = BytesMut::new();
        xp.encode(&mut b).unwrap();
        assert_eq!(&b[4..], &[7, 0xac, 2]);
        assert!(SetHealthS2C::decode_body(&mut PacketReader::new(&b[..3])).is_err());
    }
    #[test]
    fn command_string_length_and_utf16() {
        c2s_rt(
            CommandSuggestionC2S {
                id: 7,
                command: "say 한🙂".into(),
            },
            CommandSuggestionC2S::encode_body,
        );
        let mut b = BytesMut::new();
        assert!(
            CommandSuggestionC2S {
                id: 0,
                command: "a".repeat(MAX_COMMAND_CHARS + 1)
            }
            .encode_body(&mut b)
            .is_err()
        );
        assert!(b.is_empty());
    }
    struct TestSlot;
    impl CreativeSlotWire for TestSlot {
        type Stack = u8;
        fn decode_slot(&self, r: &mut PacketReader<'_>) -> ProtocolResult<u8> {
            r.read_u8()
        }
        fn encode_slot(&self, w: &mut PacketWriter<'_>, v: &u8) -> ProtocolResult<()> {
            w.write_u8(*v);
            Ok(())
        }
    }
    #[test]
    fn creative_slot_codec_delegation_not_wire_claim() {
        // Synthetic one-byte slot fixture checks i16 framing and delegation,
        // not actual ItemStack encoding. Native codec integration required.
        let p = SetCreativeModeSlotC2S {
            slot_num: -1,
            item_stack: 3,
        };
        let mut b = BytesMut::new();
        p.encode_with(&mut b, &TestSlot).unwrap();
        assert_eq!(&b[..], &[255, 255, 3]);
        assert_eq!(
            SetCreativeModeSlotC2S::decode_with(&mut PacketReader::new(&b), &TestSlot).unwrap(),
            p
        );
    }
}
