//! HUD, audio, particles, titles, and resource-pack pop codecs verified against
//! Minecraft Java Edition 26.3 (Protocol 777) `server-26.3.jar`.
#![forbid(unsafe_code)]

use bytes::BytesMut;
use uuid::Uuid;

use super::chat_commands::wire::*;
use crate::generated::packet_ids::{configuration, play};
use crate::nbt::NbtTag;
use crate::packets::ClientboundPacket;
use crate::state::ProtocolState;
use crate::types::{PacketReader, PacketWriter, ProtocolResult};

macro_rules! wire_enum {
    ($name:ident { $($variant:ident = $v:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(i32)]
        pub enum $name { $($variant = $v),+ }
        impl $name {
            fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
                match r.read_varint()? {
                    $($v => Ok(Self::$variant),)+
                    x => Err(bad(stringify!($name), x)),
                }
            }
            fn write(self, w: &mut PacketWriter<'_>) {
                w.write_varint(self as i32);
            }
        }
    }
}

// Verified against 26.3 `BossEvent$BossBarColor` (7 variants) and `BossBarOverlay` (5 variants).
wire_enum!(BossColor { Pink = 0, Blue = 1, Red = 2, Green = 3, Yellow = 4, Purple = 5, White = 6 });
wire_enum!(BossOverlay { Progress = 0, Notched6 = 1, Notched10 = 2, Notched12 = 3, Notched20 = 4 });

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BossProperties {
    pub darken_screen: bool,
    pub play_music: bool,
    pub create_world_fog: bool,
}

impl BossProperties {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let b = r.read_u8()?;
        if b & !7 != 0 {
            return Err(bad("boss properties", b.into()));
        }
        Ok(Self {
            darken_screen: b & 1 != 0,
            play_music: b & 2 != 0,
            create_world_fog: b & 4 != 0,
        })
    }

    fn write(self, w: &mut PacketWriter<'_>) {
        w.write_u8(
            u8::from(self.darken_screen)
                | (u8::from(self.play_music) << 1)
                | (u8::from(self.create_world_fog) << 2),
        );
    }
}

fn boss_progress(p: f32) -> ProtocolResult<f32> {
    finite(p, "boss progress")?;
    if !(0.0..=1.0).contains(&p) {
        return Err(bad("boss progress range", p.to_bits() as i32));
    }
    Ok(p)
}

#[derive(Debug, Clone, PartialEq)]
pub enum BossOperation {
    Add {
        name: NbtTag,
        progress: f32,
        color: BossColor,
        overlay: BossOverlay,
        properties: BossProperties,
    },
    Remove,
    UpdateProgress(f32),
    UpdateName(NbtTag),
    UpdateStyle {
        color: BossColor,
        overlay: BossOverlay,
    },
    UpdateProperties(BossProperties),
}

/// S2C `play/clientbound/minecraft:boss_event` (ID 9).
///
/// Verified against 26.3 `ClientboundBossEventPacket` (`UUID`, `OperationType` VarInt 0..=5, op body).
#[derive(Debug, Clone, PartialEq)]
pub struct BossEvent {
    pub id: Uuid,
    pub operation: BossOperation,
}

impl BossEvent {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let id = uuid(r)?;
        let operation = match r.read_varint()? {
            0 => BossOperation::Add {
                name: nbt(r)?,
                progress: boss_progress(r.read_f32()?)?,
                color: BossColor::read(r)?,
                overlay: BossOverlay::read(r)?,
                properties: BossProperties::read(r)?,
            },
            1 => BossOperation::Remove,
            2 => BossOperation::UpdateProgress(boss_progress(r.read_f32()?)?),
            3 => BossOperation::UpdateName(nbt(r)?),
            4 => BossOperation::UpdateStyle {
                color: BossColor::read(r)?,
                overlay: BossOverlay::read(r)?,
            },
            5 => BossOperation::UpdateProperties(BossProperties::read(r)?),
            v => return Err(bad("boss operation", v)),
        };
        Ok(Self { id, operation })
    }
}

impl ClientboundPacket for BossEvent {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::BOSS_EVENT;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        put_uuid(&mut w, self.id);
        match &self.operation {
            BossOperation::Add {
                name,
                progress,
                color,
                overlay,
                properties,
            } => {
                w.write_varint(0);
                put_nbt(&mut w, name)?;
                w.write_f32(boss_progress(*progress)?);
                color.write(&mut w);
                overlay.write(&mut w);
                properties.write(&mut w);
            }
            BossOperation::Remove => w.write_varint(1),
            BossOperation::UpdateProgress(p) => {
                w.write_varint(2);
                w.write_f32(boss_progress(*p)?);
            }
            BossOperation::UpdateName(name) => {
                w.write_varint(3);
                put_nbt(&mut w, name)?;
            }
            BossOperation::UpdateStyle { color, overlay } => {
                w.write_varint(4);
                color.write(&mut w);
                overlay.write(&mut w);
            }
            BossOperation::UpdateProperties(p) => {
                w.write_varint(5);
                p.write(&mut w);
            }
        }
        Ok(())
    }
}

// Verified against 26.3 `net.minecraft.sounds.SoundSource` (11 variants, including `UI = 10`).
wire_enum!(SoundSource {
    Master = 0,
    Music = 1,
    Records = 2,
    Weather = 3,
    Blocks = 4,
    Hostile = 5,
    Neutral = 6,
    Players = 7,
    Ambient = 8,
    Voice = 9,
    Ui = 10,
});

/// Direct inline sound event payload (`SoundEvent.DIRECT_STREAM_CODEC`).
#[derive(Debug, Clone, PartialEq)]
pub struct DirectSoundEvent {
    pub location: String,
    pub fixed_range: Option<f32>,
}

/// `Holder<SoundEvent>` wire codec (`SoundEvent.STREAM_CODEC` in 26.3):
/// `VarInt(0)` = direct inline `(Identifier, Optional<f32>)`; `VarInt(id + 1)` = registry ID `id`.
#[derive(Debug, Clone, PartialEq)]
pub enum SoundEventHolder {
    Registry(i32),
    Direct(DirectSoundEvent),
}

fn nonnegative_float(v: f32, field: &'static str) -> ProtocolResult<f32> {
    finite(v, field)?;
    if v < 0.0 {
        Err(bad(field, v.to_bits() as i32))
    } else {
        Ok(v)
    }
}

impl SoundEventHolder {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let holder = r.read_varint()?;
        if holder < 0 {
            return Err(bad("SoundEvent holder", holder));
        }
        if holder == 0 {
            let location = id(r)?;
            let fixed_range = if byte_bool(r)? {
                Some(nonnegative_float(r.read_f32()?, "sound range")?)
            } else {
                None
            };
            Ok(Self::Direct(DirectSoundEvent {
                location,
                fixed_range,
            }))
        } else {
            Ok(Self::Registry(holder - 1))
        }
    }

    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        match self {
            Self::Registry(id) => {
                let v = nonnegative(*id, "SoundEvent ID")?
                    .checked_add(1)
                    .ok_or_else(|| bad("SoundEvent ID overflow", *id))?;
                w.write_varint(v);
                Ok(())
            }
            Self::Direct(direct) => {
                w.write_varint(0);
                put_id(w, &direct.location)?;
                w.write_bool(direct.fixed_range.is_some());
                if let Some(range) = direct.fixed_range {
                    w.write_f32(nonnegative_float(range, "sound range")?);
                }
                Ok(())
            }
        }
    }
}

/// S2C `play/clientbound/minecraft:sound` (ID 119).
///
/// Verified against 26.3 `ClientboundSoundPacket`:
/// `SoundEvent.STREAM_CODEC`, `SoundSource (VarInt)`, `x/y/z (BE i32 in 1/8 blocks; Java `(int)(d * 8.0)`)`,
/// `volume (f32)`, `pitch (f32)`, `seed (i64)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Sound {
    pub event: SoundEventHolder,
    pub source: SoundSource,
    /// Exact wire positions in units of 1/8 block.
    pub position_eighths: [i32; 3],
    pub volume: f32,
    pub pitch: f32,
    pub seed: i64,
}

impl Sound {
    pub fn encode_position(pos: [f64; 3]) -> ProtocolResult<[i32; 3]> {
        let mut out = [0; 3];
        for (o, x) in out.iter_mut().zip(pos) {
            let fixed = (x * 8.0).trunc();
            if !fixed.is_finite() || fixed < i32::MIN as f64 || fixed > i32::MAX as f64 {
                return Err(bad("sound fixed position", -1));
            }
            *o = fixed as i32;
        }
        Ok(out)
    }

    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let event = SoundEventHolder::read(r)?;
        let source = SoundSource::read(r)?;
        let position_eighths = [r.read_i32()?, r.read_i32()?, r.read_i32()?];
        Ok(Self {
            event,
            source,
            position_eighths,
            volume: nonnegative_float(r.read_f32()?, "volume")?,
            pitch: nonnegative_float(r.read_f32()?, "pitch")?,
            seed: r.read_i64()?,
        })
    }
}

impl ClientboundPacket for Sound {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SOUND;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        self.event.write(&mut w)?;
        self.source.write(&mut w);
        for v in self.position_eighths {
            w.write_i32(v);
        }
        w.write_f32(nonnegative_float(self.volume, "volume")?);
        w.write_f32(nonnegative_float(self.pitch, "pitch")?);
        w.write_i64(self.seed);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:sound_entity` (ID 118).
///
/// Verified against 26.3 `ClientboundSoundEntityPacket`:
/// `SoundEvent.STREAM_CODEC`, `SoundSource (VarInt)`, `entity_id (VarInt)`,
/// `volume (f32)`, `pitch (f32)`, `seed (i64)`.
#[derive(Debug, Clone, PartialEq)]
pub struct SoundEntity {
    pub event: SoundEventHolder,
    pub source: SoundSource,
    pub entity_id: i32,
    pub volume: f32,
    pub pitch: f32,
    pub seed: i64,
}

impl SoundEntity {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let event = SoundEventHolder::read(r)?;
        let source = SoundSource::read(r)?;
        let entity_id = nonnegative(r.read_varint()?, "sound entity ID")?;
        Ok(Self {
            event,
            source,
            entity_id,
            volume: nonnegative_float(r.read_f32()?, "volume")?,
            pitch: nonnegative_float(r.read_f32()?, "pitch")?,
            seed: r.read_i64()?,
        })
    }
}

impl ClientboundPacket for SoundEntity {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SOUND_ENTITY;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        self.event.write(&mut w)?;
        self.source.write(&mut w);
        w.write_varint(nonnegative(self.entity_id, "sound entity ID")?);
        w.write_f32(nonnegative_float(self.volume, "volume")?);
        w.write_f32(nonnegative_float(self.pitch, "pitch")?);
        w.write_i64(self.seed);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:stop_sound` (ID 121).
///
/// Verified against 26.3 `ClientboundStopSoundPacket`:
/// `flags (u8: bit 0 = has source, bit 1 = has sound)`, optional `SoundSource`, optional `Identifier`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StopSound {
    pub source: Option<SoundSource>,
    pub sound: Option<String>,
}

impl StopSound {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let f = r.read_u8()?;
        if f & !3 != 0 {
            return Err(bad("stop_sound flags", f.into()));
        }
        let source = if f & 1 != 0 {
            Some(SoundSource::read(r)?)
        } else {
            None
        };
        let sound = if f & 2 != 0 { Some(id(r)?) } else { None };
        Ok(Self { source, sound })
    }
}

impl ClientboundPacket for StopSound {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::STOP_SOUND;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_u8(u8::from(self.source.is_some()) | (u8::from(self.sound.is_some()) << 1));
        if let Some(source) = self.source {
            source.write(&mut w);
        }
        if let Some(sound) = &self.sound {
            put_id(&mut w, sound)?;
        }
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:clear_titles` (ID 14).
///
/// Verified against 26.3 `ClientboundClearTitlesPacket`: single `bool resetTimes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClearTitles {
    pub reset_times: bool,
}

impl ClearTitles {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            reset_times: byte_bool(r)?,
        })
    }
}

impl ClientboundPacket for ClearTitles {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::CLEAR_TITLES;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        PacketWriter::new(buf).write_bool(self.reset_times);
        Ok(())
    }
}

// Verified against 26.3 `ClientboundLevelParticlesPacket$RandomizationType`.
wire_enum!(ParticleRandomizationType {
    Default = 0,
    Alternative = 1,
    AlternativeWithSpeed = 2,
});

/// Registry-backed particle options (`ParticleTypes.STREAM_CODEC` = `VarInt(type_id)` + unframed options).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParticleOptions {
    type_id: i32,
    options: Vec<u8>,
}

impl ParticleOptions {
    /// Constructs options for a simple (`SimpleParticleType`) particle with empty option payload.
    pub fn simple(type_id: i32) -> ProtocolResult<Self> {
        nonnegative(type_id, "particle registry ID")?;
        Ok(Self {
            type_id,
            options: Vec::new(),
        })
    }

    /// Constructs options with an explicit caller-validated payload.
    pub fn new(
        type_id: i32,
        options: Vec<u8>,
        validate: impl FnOnce(i32, &[u8]) -> ProtocolResult<()>,
    ) -> ProtocolResult<Self> {
        nonnegative(type_id, "particle registry ID")?;
        bounded(options.len(), MAX_BLOB)?;
        validate(type_id, &options)?;
        Ok(Self { type_id, options })
    }

    pub fn type_id(&self) -> i32 {
        self.type_id
    }

    pub fn options(&self) -> &[u8] {
        &self.options
    }
}

/// S2C `play/clientbound/minecraft:level_particles` (ID 48).
///
/// Verified against 26.3 `ClientboundLevelParticlesPacket.STREAM_CODEC`:
/// 1. `particle` (`ParticleTypes.STREAM_CODEC` — FIRST on the wire in 26.3!)
/// 2. `override_limiter` (`bool`)
/// 3. `always_show` (`bool`)
/// 4. `x, y, z` (`f64, f64, f64`)
/// 5. `x_dist, y_dist, z_dist` (`f32, f32, f32`)
/// 6. `x_max_speed, y_max_speed, z_max_speed` (`f32, f32, f32`)
/// 7. `count` (`VarInt`)
/// 8. `randomization_type` (`RandomizationType` `VarInt`: 0..=2)
#[derive(Debug, Clone, PartialEq)]
pub struct LevelParticles {
    pub particle: ParticleOptions,
    pub override_limiter: bool,
    pub always_show: bool,
    pub position: [f64; 3],
    pub offset: [f32; 3],
    pub max_speed: [f32; 3],
    pub count: i32,
    pub randomization_type: ParticleRandomizationType,
}

impl LevelParticles {
    /// Decodes a 26.3 `ClientboundLevelParticlesPacket` body.
    ///
    /// Because `particle` precedes the remaining fields and its option payload is unframed,
    /// `decode_options` must consume the exact option bytes for `type_id` from `r`.
    pub fn decode_body_with(
        r: &mut PacketReader<'_>,
        decode_options: impl FnOnce(i32, &mut PacketReader<'_>) -> ProtocolResult<Vec<u8>>,
    ) -> ProtocolResult<Self> {
        let type_id = nonnegative(r.read_varint()?, "particle registry ID")?;
        let options = decode_options(type_id, r)?;
        bounded(options.len(), MAX_BLOB)?;
        let particle = ParticleOptions { type_id, options };
        let override_limiter = byte_bool(r)?;
        let always_show = byte_bool(r)?;
        let position = [
            finite64(r.read_f64()?, "particle x")?,
            finite64(r.read_f64()?, "particle y")?,
            finite64(r.read_f64()?, "particle z")?,
        ];
        let offset = [
            finite(r.read_f32()?, "particle dx")?,
            finite(r.read_f32()?, "particle dy")?,
            finite(r.read_f32()?, "particle dz")?,
        ];
        let max_speed = [
            finite(r.read_f32()?, "particle sx")?,
            finite(r.read_f32()?, "particle sy")?,
            finite(r.read_f32()?, "particle sz")?,
        ];
        let count = nonnegative(r.read_varint()?, "particle count")?;
        let randomization_type = ParticleRandomizationType::read(r)?;
        Ok(Self {
            particle,
            override_limiter,
            always_show,
            position,
            offset,
            max_speed,
            count,
            randomization_type,
        })
    }
}

impl ClientboundPacket for LevelParticles {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::LEVEL_PARTICLES;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_varint(self.particle.type_id);
        put_raw(&mut w, &self.particle.options);
        w.write_bool(self.override_limiter);
        w.write_bool(self.always_show);
        for x in self.position {
            w.write_f64(finite64(x, "particle position")?);
        }
        for x in self.offset {
            w.write_f32(finite(x, "particle offset")?);
        }
        for x in self.max_speed {
            w.write_f32(finite(x, "particle max speed")?);
        }
        w.write_varint(nonnegative(self.count, "particle count")?);
        self.randomization_type.write(&mut w);
        Ok(())
    }
}

/// S2C `play/clientbound/minecraft:resource_pack_pop` (ID 81).
///
/// Verified against 26.3 `ClientboundResourcePackPopPacket`: `Optional<UUID>` (`bool` + 16B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResourcePackPop {
    /// `None` removes all server resource packs.
    pub id: Option<Uuid>,
}

impl ResourcePackPop {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            id: if byte_bool(r)? { Some(uuid(r)?) } else { None },
        })
    }
}

impl ClientboundPacket for ResourcePackPop {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::RESOURCE_PACK_POP;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        w.write_bool(self.id.is_some());
        if let Some(id) = self.id {
            put_uuid(&mut w, id);
        }
        Ok(())
    }
}

/// S2C `configuration/clientbound/minecraft:resource_pack_pop` (ID 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConfigResourcePackPop(pub ResourcePackPop);

impl ClientboundPacket for ConfigResourcePackPop {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::RESOURCE_PACK_POP;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        self.0.encode(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt<T: ClientboundPacket + PartialEq + std::fmt::Debug>(
        p: T,
        decode: impl FnOnce(&mut PacketReader<'_>) -> ProtocolResult<T>,
    ) {
        let mut a = BytesMut::new();
        p.encode(&mut a).unwrap();
        let mut r = PacketReader::new(&a);
        let q = decode(&mut r).unwrap();
        end(&mut r, T::PACKET_ID).unwrap();
        assert_eq!(p, q);
    }

    #[test]
    fn boss_event_round_trip() {
        let name = NbtTag::String("boss".into());
        let properties = BossProperties {
            darken_screen: true,
            play_music: false,
            create_world_fog: true,
        };
        for operation in [
            BossOperation::Add {
                name: name.clone(),
                progress: 0.5,
                color: BossColor::Red,
                overlay: BossOverlay::Notched10,
                properties,
            },
            BossOperation::Remove,
            BossOperation::UpdateProgress(0.25),
            BossOperation::UpdateName(name),
            BossOperation::UpdateStyle {
                color: BossColor::Blue,
                overlay: BossOverlay::Progress,
            },
            BossOperation::UpdateProperties(properties),
        ] {
            rt(
                BossEvent {
                    id: Uuid::from_u128(42),
                    operation,
                },
                BossEvent::decode_body,
            );
        }
    }

    #[test]
    fn sound_and_sound_entity_round_trip_including_ui_source() {
        let position_eighths = Sound::encode_position([1.25, -2.375, -0.2]).unwrap();
        assert_eq!(position_eighths, [10, -19, -1]);
        for event in [
            SoundEventHolder::Direct(DirectSoundEvent {
                location: "minecraft:entity.player.levelup".into(),
                fixed_range: None,
            }),
            SoundEventHolder::Direct(DirectSoundEvent {
                location: "minecraft:ui.button.click".into(),
                fixed_range: Some(32.0),
            }),
            SoundEventHolder::Registry(42),
        ] {
            rt(
                Sound {
                    event: event.clone(),
                    source: SoundSource::Ui,
                    position_eighths,
                    volume: 1.0,
                    pitch: 0.75,
                    seed: -42,
                },
                Sound::decode_body,
            );
            rt(
                SoundEntity {
                    event,
                    source: SoundSource::Players,
                    entity_id: 77,
                    volume: 0.8,
                    pitch: 1.2,
                    seed: 99,
                },
                SoundEntity::decode_body,
            );
        }
    }

    #[test]
    fn stop_sound_and_clear_titles_round_trip() {
        for source in [None, Some(SoundSource::Music), Some(SoundSource::Ui)] {
            for sound in [None, Some("minecraft:music.game".into())] {
                rt(StopSound { source, sound }, StopSound::decode_body);
            }
        }
        rt(ClearTitles { reset_times: false }, ClearTitles::decode_body);
        rt(ClearTitles { reset_times: true }, ClearTitles::decode_body);
    }

    #[test]
    fn particles_26_3_wire_order_round_trip() {
        let particle = ParticleOptions::new(42, vec![1, 2, 3], |id, bytes| {
            if id == 42 && bytes == [1, 2, 3] {
                Ok(())
            } else {
                Err(bad("fixture particle", id))
            }
        })
        .unwrap();
        let pkt = LevelParticles {
            particle,
            override_limiter: true,
            always_show: false,
            position: [1.25, 2.0, -3.125],
            offset: [0.1, 0.2, 0.3],
            max_speed: [0.01, 0.02, 0.03],
            count: 300,
            randomization_type: ParticleRandomizationType::AlternativeWithSpeed,
        };
        let mut buf = BytesMut::new();
        pkt.encode(&mut buf).unwrap();
        // Particle type_id (42) + options ([1,2,3]) MUST come first on the wire in 26.3.
        assert_eq!(&buf[..4], &[42, 1, 2, 3]);
        // Last byte is randomization_type = 2.
        assert_eq!(buf[buf.len() - 1], 2);
        let mut r = PacketReader::new(&buf);
        let decoded = LevelParticles::decode_body_with(&mut r, |id, r| {
            assert_eq!(id, 42);
            Ok(r.read_bytes(3)?.to_vec())
        })
        .unwrap();
        end(&mut r, LevelParticles::PACKET_ID).unwrap();
        assert_eq!(decoded, pkt);
    }

    #[test]
    fn resource_pack_pop_round_trip() {
        for id in [None, Some(Uuid::from_u128(42))] {
            rt(ResourcePackPop { id }, ResourcePackPop::decode_body);
        }
    }
}
