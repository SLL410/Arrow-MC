#![forbid(unsafe_code)]
//! Protocol 777 C2S packet bodies only (no packet id/length inside body).
//! All nine bodies re-audited against the pinned MC 26.3 nested server JAR
//! (SHA256 a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6).
//! Official constructors/STREAM_CODEC include bounded EditBook optional
//! title, SignTextSlot ordinal, JigsawBlock string joint and signed priorities,
//! StructureBlock numeric modes/offset/size, Rotation idMapper, UTF8(128) data.
//! Strict local malformed-input admission still rejects Java fallback/clamps;
//! no native authorization or external client/oracle acceptance implied.
//! These DTOs grant NO permission. Native authenticated owner, exact scope,
//! connection/entity/BE generation, edit lease/revision and OP/creative/
//! command-block policy checks are required before any action. Structure
//! names are never filesystem paths here; tag requests do not expose NBT.
use super::chat_commands::{strict_c2s_varint, strict_c2s_varlong};
use crate::{
    generated::packet_ids::play,
    packets::ServerboundPacket,
    state::ProtocolState,
    types::{BlockPos, Identifier, PacketReader, PacketWriter, ProtocolError, ProtocolResult},
};
use bytes::BytesMut;
const MAX_PACKET: usize = 512 * 1024;
const MAX_TEXT: usize = 32_767;
const MAX_PAGES: usize = 100;
const MAX_PAGE: usize = 1024;
const MAX_TITLE: usize = 32;
const MAX_SIGN: usize = 384;
const MAX_STRUCTURE_NAME: usize = MAX_TEXT; // official FriendlyByteBuf.readUtf()
const MAX_STRUCTURE_DATA: usize = 128; // constructor @168 sipush 128
fn invalid(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn bound(n: usize, max: usize) -> ProtocolResult<usize> {
    if n <= max {
        Ok(n)
    } else {
        Err(ProtocolError::LengthExceedsLimit { len: n, max })
    }
}
fn count(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<usize> {
    let n = strict_c2s_varint(r)?;
    if n < 0 {
        return Err(ProtocolError::NegativeLength(n));
    }
    bound(n as usize, max)
}
fn put_count(w: &mut PacketWriter<'_>, n: usize, max: usize) -> ProtocolResult<()> {
    bound(n, max.min(i32::MAX as usize))?;
    w.write_varint(n as i32);
    Ok(())
}
// Java UTF-8 string framing is VarInt number of BYTES; length constraint
// is UTF-16 code units (not Rust char count), with at most 3*max bytes.
// Validate byte prefix before borrowing/allocating. No lossy UTF-8.
fn str_check(s: &str, max: usize) -> ProtocolResult<()> {
    bound(s.len(), max.saturating_mul(3))?;
    let n = s.encode_utf16().count();
    if n > max {
        return Err(ProtocolError::StringTooLong {
            len: n,
            max,
            max_chars: max,
        });
    }
    Ok(())
}
fn string(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<String> {
    let len = count(r, max.saturating_mul(3))?;
    let text = std::str::from_utf8(r.read_bytes(len)?)?;
    str_check(text, max)?;
    Ok(text.to_owned())
}
fn put_string(w: &mut PacketWriter<'_>, s: &str, max: usize) -> ProtocolResult<()> {
    str_check(s, max)?;
    put_count(w, s.len(), max.saturating_mul(3))?;
    w.write_slice(s.as_bytes());
    Ok(())
}
fn id(r: &mut PacketReader<'_>) -> ProtocolResult<Identifier> {
    Identifier::parse(&string(r, MAX_TEXT)?)
}
fn put_id(w: &mut PacketWriter<'_>, v: &Identifier) -> ProtocolResult<()> {
    put_string(w, v.as_str(), MAX_TEXT)
}
// Canonical sender only: reject reserved bits and noncanonical Boolean bytes
// rather than inheriting Netty's nonzero->true behavior. This is local policy.
fn boolean(r: &mut PacketReader<'_>) -> ProtocolResult<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        v => Err(invalid("boolean", i32::from(v))),
    }
}
fn flags(v: u8, mask: u8) -> ProtocolResult<u8> {
    if v & !mask == 0 {
        Ok(v)
    } else {
        Err(invalid("reserved flag bits", i32::from(v)))
    }
}
fn range(v: i32, min: i32, max: i32, kind: &'static str) -> ProtocolResult<i32> {
    if (min..=max).contains(&v) {
        Ok(v)
    } else {
        Err(invalid(kind, v))
    }
}
fn enum_u8(r: &mut PacketReader<'_>, max: u8, kind: &'static str) -> ProtocolResult<u8> {
    Ok(range(strict_c2s_varint(r)?, 0, i32::from(max), kind)? as u8)
}
fn put_enum(w: &mut PacketWriter<'_>, v: u8, max: u8, kind: &'static str) -> ProtocolResult<()> {
    w.write_varint(range(i32::from(v), 0, i32::from(max), kind)?);
    Ok(())
}
fn put_pos(w: &mut PacketWriter<'_>, p: BlockPos) -> ProtocolResult<()> {
    if BlockPos::unpack(p.pack()) != p {
        return Err(invalid("unrepresentable packed block pos", -1));
    }
    w.write_block_pos(p);
    Ok(())
}
fn finish(r: &PacketReader<'_>, packet_id: i32) -> ProtocolResult<()> {
    if r.is_empty() {
        Ok(())
    } else {
        Err(ProtocolError::TrailingBytes {
            remaining: r.remaining(),
            packet_id,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditBookC2S {
    pub slot: i32,
    pub pages: Vec<String>,
    pub title: Option<String>,
}
impl ServerboundPacket for EditBookC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::EDIT_BOOK;
    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        bound(reader.remaining(), MAX_PACKET)?;
        let r = &mut *reader;
        let value = (|| -> ProtocolResult<Self> {
            let slot = range(strict_c2s_varint(r)?, 0, i32::MAX, "book slot")?;
            let n = count(r, MAX_PAGES)?;
            let mut pages = Vec::with_capacity(n);
            for _ in 0..n {
                pages.push(string(r, MAX_PAGE)?);
            }
            // Official EditBook <clinit> UTF8(32) + ByteBufCodecs.optional boolean prefix.
            let title = if boolean(r)? {
                Some(string(r, MAX_TITLE)?)
            } else {
                None
            };
            Ok(Self { slot, pages, title })
        })()?;
        finish(r, Self::PACKET_ID)?;
        Ok(value)
    }
}
impl EditBookC2S {
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut staged = BytesMut::new();
        let s = self;
        {
            let mut writer = PacketWriter::new(&mut staged);
            let w = &mut writer;
            (|| -> ProtocolResult<()> {
                w.write_varint(range(s.slot, 0, i32::MAX, "book slot")?);
                put_count(w, s.pages.len(), MAX_PAGES)?;
                for p in &s.pages {
                    put_string(w, p, MAX_PAGE)?;
                }
                w.write_bool(s.title.is_some());
                if let Some(title) = &s.title {
                    put_string(w, title, MAX_TITLE)?;
                }
                Ok(())
            })()?;
        }
        bound(staged.len(), MAX_PACKET)?;
        buf.extend_from_slice(&staged);
        Ok(())
    }
}

// Slot is an index only. Native actual hotbar/offhand writable book, owner
// revision and signing authorization must be checked; no mutation here.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum SignTextSlot {
    Back = 0,
    Front = 1,
}
impl SignTextSlot {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match strict_c2s_varint(r)? {
            0 => Ok(Self::Back),
            1 => Ok(Self::Front),
            v => Err(invalid("sign slot", v)),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignUpdateC2S {
    pub pos: BlockPos,
    pub lines: [String; 4],
    pub slot: SignTextSlot,
}
impl ServerboundPacket for SignUpdateC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::SIGN_UPDATE;
    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        bound(reader.remaining(), MAX_PACKET)?;
        let r = &mut *reader;
        let value = (|| -> ProtocolResult<Self> {
            let pos = r.read_block_pos()?;
            // fixedSizeList(4) has NO array-count prefix. Each line has its UTF8 prefix.
            let lines = [
                string(r, MAX_SIGN)?,
                string(r, MAX_SIGN)?,
                string(r, MAX_SIGN)?,
                string(r, MAX_SIGN)?,
            ];
            let slot = SignTextSlot::read(r)?;
            Ok(Self { pos, lines, slot })
        })()?;
        finish(r, Self::PACKET_ID)?;
        Ok(value)
    }
}
impl SignUpdateC2S {
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut staged = BytesMut::new();
        let s = self;
        {
            let mut writer = PacketWriter::new(&mut staged);
            let w = &mut writer;
            (|| -> ProtocolResult<()> {
                put_pos(w, s.pos)?;
                for line in &s.lines {
                    put_string(w, line, MAX_SIGN)?;
                }
                w.write_varint(s.slot as i32);
                Ok(())
            })()?;
        }
        bound(staged.len(), MAX_PACKET)?;
        buf.extend_from_slice(&staged);
        Ok(())
    }
}

// Official SignTextSlot.<clinit> BACK=0, FRONT=1, idMapper VarInt.
// Keep the stricter local invalid-ID rejection (Java ZERO fallback). Native editor token/side and BE
// incarnation must match; never infer active side from viewing direction.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum CommandBlockMode {
    Sequence = 0,
    Auto = 1,
    Redstone = 2,
}
impl CommandBlockMode {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match strict_c2s_varint(r)? {
            0 => Ok(Self::Sequence),
            1 => Ok(Self::Auto),
            2 => Ok(Self::Redstone),
            v => Err(invalid("command block mode", v)),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetCommandBlockC2S {
    pub pos: BlockPos,
    pub command: String,
    pub mode: CommandBlockMode,
    pub track_output: bool,
    pub conditional: bool,
    pub automatic: bool,
}
impl ServerboundPacket for SetCommandBlockC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::SET_COMMAND_BLOCK;
    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        bound(reader.remaining(), MAX_PACKET)?;
        let r = &mut *reader;
        let value = (|| -> ProtocolResult<Self> {
            let pos = r.read_block_pos()?;
            let command = string(r, MAX_TEXT)?;
            let mode = CommandBlockMode::read(r)?;
            let f = flags(r.read_u8()?, 0x07)?;
            Ok(Self {
                pos,
                command,
                mode,
                track_output: f & 1 != 0,
                conditional: f & 2 != 0,
                automatic: f & 4 != 0,
            })
        })()?;
        finish(r, Self::PACKET_ID)?;
        Ok(value)
    }
}
impl SetCommandBlockC2S {
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut staged = BytesMut::new();
        let s = self;
        {
            let mut writer = PacketWriter::new(&mut staged);
            let w = &mut writer;
            (|| -> ProtocolResult<()> {
                put_pos(w, s.pos)?;
                put_string(w, &s.command, MAX_TEXT)?;
                w.write_varint(s.mode as i32);
                let f = u8::from(s.track_output)
                    | (u8::from(s.conditional) << 1)
                    | (u8::from(s.automatic) << 2);
                w.write_u8(f);
                Ok(())
            })()?;
        }
        bound(staged.len(), MAX_PACKET)?;
        buf.extend_from_slice(&staged);
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetCommandMinecartC2S {
    pub entity_id: i32,
    pub command: String,
    pub track_output: bool,
}
impl ServerboundPacket for SetCommandMinecartC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::SET_COMMAND_MINECART;
    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        bound(reader.remaining(), MAX_PACKET)?;
        let r = &mut *reader;
        let value = (|| -> ProtocolResult<Self> {
            Ok(Self {
                entity_id: strict_c2s_varint(r)?,
                command: string(r, MAX_TEXT)?,
                track_output: boolean(r)?,
            })
        })()?;
        finish(r, Self::PACKET_ID)?;
        Ok(value)
    }
}
impl SetCommandMinecartC2S {
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut staged = BytesMut::new();
        let s = self;
        {
            let mut writer = PacketWriter::new(&mut staged);
            let w = &mut writer;
            (|| -> ProtocolResult<()> {
                w.write_varint(s.entity_id);
                put_string(w, &s.command, MAX_TEXT)?;
                w.write_bool(s.track_output);
                Ok(())
            })()?;
        }
        bound(staged.len(), MAX_PACKET)?;
        buf.extend_from_slice(&staged);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JigsawJoint {
    Rollable,
    Aligned,
}
impl JigsawJoint {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rollable => "rollable",
            Self::Aligned => "aligned",
        }
    }
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match string(r, 16)?.as_str() {
            "rollable" => Ok(Self::Rollable),
            "aligned" => Ok(Self::Aligned),
            _ => Err(invalid("jigsaw joint", -1)),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetJigsawBlockC2S {
    pub pos: BlockPos,
    pub name: Identifier,
    pub target: Identifier,
    pub pool: Identifier,
    pub final_state: String,
    pub joint: JigsawJoint,
    pub selection_priority: i32,
    pub placement_priority: i32,
}
impl ServerboundPacket for SetJigsawBlockC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::SET_JIGSAW_BLOCK;
    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        bound(reader.remaining(), MAX_PACKET)?;
        let r = &mut *reader;
        let value = (|| -> ProtocolResult<Self> {
            let pos = r.read_block_pos()?;
            let name = id(r)?;
            let target = id(r)?;
            let pool = id(r)?;
            let final_state = string(r, MAX_TEXT)?;
            let joint = JigsawJoint::read(r)?;
            // Official readVarInt @66 and @74: signed priorities.
            let selection_priority = strict_c2s_varint(r)?;
            let placement_priority = strict_c2s_varint(r)?;
            Ok(Self {
                pos,
                name,
                target,
                pool,
                final_state,
                joint,
                selection_priority,
                placement_priority,
            })
        })()?;
        finish(r, Self::PACKET_ID)?;
        Ok(value)
    }
}
impl SetJigsawBlockC2S {
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut staged = BytesMut::new();
        let s = self;
        {
            let mut writer = PacketWriter::new(&mut staged);
            let w = &mut writer;
            (|| -> ProtocolResult<()> {
                put_pos(w, s.pos)?;
                put_id(w, &s.name)?;
                put_id(w, &s.target)?;
                put_id(w, &s.pool)?;
                put_string(w, &s.final_state, MAX_TEXT)?;
                put_string(w, s.joint.as_str(), 16)?;
                w.write_varint(s.selection_priority);
                w.write_varint(s.placement_priority);
                Ok(())
            })()?;
        }
        bound(staged.len(), MAX_PACKET)?;
        buf.extend_from_slice(&staged);
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JigsawGenerateC2S {
    pub pos: BlockPos,
    pub levels: i32,
    pub keep_jigsaws: bool,
}
impl ServerboundPacket for JigsawGenerateC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::JIGSAW_GENERATE;
    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        bound(reader.remaining(), MAX_PACKET)?;
        let r = &mut *reader;
        let value = (|| -> ProtocolResult<Self> {
            Ok(Self {
                pos: r.read_block_pos()?,
                levels: range(strict_c2s_varint(r)?, 0, 20, "jigsaw depth")?,
                keep_jigsaws: boolean(r)?,
            })
        })()?;
        finish(r, Self::PACKET_ID)?;
        Ok(value)
    }
}
impl JigsawGenerateC2S {
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut staged = BytesMut::new();
        let s = self;
        {
            let mut writer = PacketWriter::new(&mut staged);
            let w = &mut writer;
            (|| -> ProtocolResult<()> {
                put_pos(w, s.pos)?;
                w.write_varint(range(s.levels, 0, 20, "jigsaw depth")?);
                w.write_bool(s.keep_jigsaws);
                Ok(())
            })()?;
        }
        bound(staged.len(), MAX_PACKET)?;
        buf.extend_from_slice(&staged);
        Ok(())
    }
}

// Native jigsaw pool/registry/final-state parser, node+volume+chunk budgets
// and operator owner permissions remain mandatory; packet depth alone is
// not a work bound or authority to generate structures.

fn read_i8_3(r: &mut PacketReader<'_>) -> ProtocolResult<[i8; 3]> {
    Ok([r.read_i8()?, r.read_i8()?, r.read_i8()?])
}
fn put_i8_3(w: &mut PacketWriter<'_>, a: [i8; 3]) {
    for x in a {
        w.write_i8(x)
    }
}
fn offset(v: [i8; 3]) -> ProtocolResult<[i8; 3]> {
    for x in v {
        range(i32::from(x), -48, 48, "structure offset")?;
    }
    Ok(v)
}
fn size(v: [i8; 3]) -> ProtocolResult<[i8; 3]> {
    for x in v {
        range(i32::from(x), 0, 48, "structure size")?;
    }
    Ok(v)
}
fn integrity(v: f32) -> ProtocolResult<f32> {
    if v.is_finite() && (0.0..=1.0).contains(&v) {
        Ok(v)
    } else {
        Err(invalid("structure integrity", -1))
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct SetStructureBlockC2S {
    pub pos: BlockPos,
    pub update_type: u8,
    pub mode: u8,
    pub name: String,
    pub offset: [i8; 3],
    pub size: [i8; 3],
    pub mirror: u8,
    pub rotation: u8,
    pub metadata: String,
    pub integrity: f32,
    pub seed: i64,
    pub flags: u8,
}
impl SetStructureBlockC2S {
    pub fn ignore_entities(&self) -> bool {
        self.flags & 1 != 0
    }
    pub fn show_air(&self) -> bool {
        self.flags & 2 != 0
    }
    pub fn show_bounding_box(&self) -> bool {
        self.flags & 4 != 0
    }
    pub fn strict(&self) -> bool {
        self.flags & 8 != 0
    }
}
// Official constructor fields @6,16,29,40,55..131,141,151,171,179,194,199.
// Rotation uses idMapper VarInt. Java clamps finite offset/size/integrity;
// this decoder intentionally rejects out-of-domain values before native use.
impl ServerboundPacket for SetStructureBlockC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::SET_STRUCTURE_BLOCK;
    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        bound(reader.remaining(), MAX_PACKET)?;
        let r = &mut *reader;
        let value = (|| -> ProtocolResult<Self> {
            let pos = r.read_block_pos()?;
            let update_type = enum_u8(r, 3, "structure update")?;
            let mode = enum_u8(r, 3, "structure mode")?;
            let name = string(r, MAX_STRUCTURE_NAME)?;
            let offset = offset(read_i8_3(r)?)?;
            let size = size(read_i8_3(r)?)?;
            let mirror = enum_u8(r, 2, "structure mirror")?;
            let rotation = enum_u8(r, 3, "structure rotation")?;
            let metadata = string(r, MAX_STRUCTURE_DATA)?;
            let integrity = integrity(r.read_f32()?)?;
            let seed = strict_c2s_varlong(r)?;
            let flags = flags(r.read_u8()?, 15)?;
            Ok(Self {
                pos,
                update_type,
                mode,
                name,
                offset,
                size,
                mirror,
                rotation,
                metadata,
                integrity,
                seed,
                flags,
            })
        })()?;
        finish(r, Self::PACKET_ID)?;
        Ok(value)
    }
}
impl SetStructureBlockC2S {
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut staged = BytesMut::new();
        let s = self;
        {
            let mut writer = PacketWriter::new(&mut staged);
            let w = &mut writer;
            (|| -> ProtocolResult<()> {
                put_pos(w, s.pos)?;
                put_enum(w, s.update_type, 3, "structure update")?;
                put_enum(w, s.mode, 3, "structure mode")?;
                put_string(w, &s.name, MAX_STRUCTURE_NAME)?;
                put_i8_3(w, offset(s.offset)?);
                put_i8_3(w, size(s.size)?);
                put_enum(w, s.mirror, 2, "structure mirror")?;
                put_enum(w, s.rotation, 3, "structure rotation")?;
                put_string(w, &s.metadata, MAX_STRUCTURE_DATA)?;
                w.write_f32(integrity(s.integrity)?);
                w.write_varlong(s.seed);
                w.write_u8(flags(s.flags, 15)?);
                Ok(())
            })()?;
        }
        bound(staged.len(), MAX_PACKET)?;
        buf.extend_from_slice(&staged);
        Ok(())
    }
}

// Offset/size bounds match the official constructor clamp domain, but
// invalid inputs are deliberately rejected instead of silently clamped. Native validates structure resource key and approved
// registry root, checked translated positions, size/volume and actual BE.
// No direct filesystem access or command dispatch from decoded data.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockEntityTagQueryC2S {
    pub transaction_id: i32,
    pub pos: BlockPos,
}
impl ServerboundPacket for BlockEntityTagQueryC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::BLOCK_ENTITY_TAG_QUERY;
    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        bound(reader.remaining(), MAX_PACKET)?;
        let r = &mut *reader;
        let value = (|| -> ProtocolResult<Self> {
            Ok(Self {
                transaction_id: strict_c2s_varint(r)?,
                pos: r.read_block_pos()?,
            })
        })()?;
        finish(r, Self::PACKET_ID)?;
        Ok(value)
    }
}
impl BlockEntityTagQueryC2S {
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut staged = BytesMut::new();
        let s = self;
        {
            let mut writer = PacketWriter::new(&mut staged);
            let w = &mut writer;
            w.write_varint(s.transaction_id);
            put_pos(w, s.pos)?;
        }
        bound(staged.len(), MAX_PACKET)?;
        buf.extend_from_slice(&staged);
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntityTagQueryC2S {
    pub transaction_id: i32,
    pub entity_id: i32,
}
impl ServerboundPacket for EntityTagQueryC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::ENTITY_TAG_QUERY;
    fn decode(reader: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        bound(reader.remaining(), MAX_PACKET)?;
        let r = &mut *reader;
        let value = (|| -> ProtocolResult<Self> {
            Ok(Self {
                transaction_id: strict_c2s_varint(r)?,
                entity_id: strict_c2s_varint(r)?,
            })
        })()?;
        finish(r, Self::PACKET_ID)?;
        Ok(value)
    }
}
impl EntityTagQueryC2S {
    pub fn encode_body(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut staged = BytesMut::new();
        let s = self;
        {
            let mut writer = PacketWriter::new(&mut staged);
            let w = &mut writer;
            w.write_varint(s.transaction_id);
            w.write_varint(s.entity_id);
        }
        bound(staged.len(), MAX_PACKET)?;
        buf.extend_from_slice(&staged);
        Ok(())
    }
}

// Requests contain no NBT. Native ACL/redaction and exact scope/incarnation
// before any response. transaction_id is opaque signed VarInt, not a token.

#[cfg(test)]
mod tests {
    use super::*;
    fn p() -> BlockPos {
        BlockPos::new(0, 0, 0)
    }
    macro_rules! rt {
        ($t:ty,$v:expr) => {{
            let v = $v;
            let mut b = BytesMut::new();
            v.encode_body(&mut b).unwrap();
            assert_eq!(<$t>::decode(&mut PacketReader::new(&b)).unwrap(), v);
            let mut bad = b.clone();
            bad.extend_from_slice(&[0]);
            assert!(matches!(
                <$t>::decode(&mut PacketReader::new(&bad)),
                Err(ProtocolError::TrailingBytes { .. })
            ));
            b
        }};
    }
    #[test]
    fn edit_book() {
        let b = rt!(
            EditBookC2S,
            EditBookC2S {
                slot: 40,
                pages: vec!["A".into(), "😀".into()],
                title: Some("x".into())
            }
        );
        assert_eq!(
            &b[..],
            &[40, 2, 1, b'A', 4, 0xf0, 0x9f, 0x98, 0x80, 1, 1, b'x']
        );
        let b = rt!(
            EditBookC2S,
            EditBookC2S {
                slot: 0,
                pages: vec![],
                title: None
            }
        );
        assert_eq!(&b[..], &[0, 0, 0]);
        assert!(EditBookC2S::decode(&mut PacketReader::new(&[0, 101])).is_err());
    }
    #[test]
    fn sign() {
        let b = rt!(
            SignUpdateC2S,
            SignUpdateC2S {
                pos: p(),
                lines: ["a".into(), "b".into(), "c".into(), "d".into()],
                slot: SignTextSlot::Front
            }
        );
        assert_eq!(
            &b[..],
            &[
                0, 0, 0, 0, 0, 0, 0, 0, 1, b'a', 1, b'b', 1, b'c', 1, b'd', 1
            ]
        );
        let mut bad = b.clone();
        *bad.last_mut().unwrap() = 2;
        assert!(SignUpdateC2S::decode(&mut PacketReader::new(&bad)).is_err());
    }
    #[test]
    fn command_block() {
        let b = rt!(
            SetCommandBlockC2S,
            SetCommandBlockC2S {
                pos: p(),
                command: "say a".into(),
                mode: CommandBlockMode::Redstone,
                track_output: true,
                conditional: false,
                automatic: true
            }
        );
        assert_eq!(&b[8..], &[5, b's', b'a', b'y', b' ', b'a', 2, 5]);
        let mut bad = b.clone();
        *bad.last_mut().unwrap() = 0x80;
        assert!(SetCommandBlockC2S::decode(&mut PacketReader::new(&bad)).is_err());
    }
    #[test]
    fn minecart() {
        let b = rt!(
            SetCommandMinecartC2S,
            SetCommandMinecartC2S {
                entity_id: 300,
                command: "".into(),
                track_output: true
            }
        );
        assert_eq!(&b[..], &[0xac, 2, 0, 1]);
        assert!(SetCommandMinecartC2S::decode(&mut PacketReader::new(&[1, 0, 2])).is_err());
    }
    #[test]
    fn jigsaw_block() {
        let key = || Identifier::minecraft("x").unwrap();
        let b = rt!(
            SetJigsawBlockC2S,
            SetJigsawBlockC2S {
                pos: p(),
                name: key(),
                target: key(),
                pool: key(),
                final_state: "minecraft:air".into(),
                joint: JigsawJoint::Aligned,
                selection_priority: -1,
                placement_priority: 300
            }
        );
        assert_eq!(&b[b.len() - 7..], &[0xff, 0xff, 0xff, 0xff, 0x0f, 0xac, 2]);
    }
    #[test]
    fn jigsaw_generate() {
        let b = rt!(
            JigsawGenerateC2S,
            JigsawGenerateC2S {
                pos: p(),
                levels: 20,
                keep_jigsaws: false
            }
        );
        assert_eq!(&b[8..], &[20, 0]);
        assert!(
            JigsawGenerateC2S {
                pos: p(),
                levels: 21,
                keep_jigsaws: false
            }
            .encode_body(&mut BytesMut::new())
            .is_err()
        );
    }
    #[test]
    fn structure() {
        let mut v = SetStructureBlockC2S {
            pos: p(),
            update_type: 3,
            mode: 1,
            name: "x".into(),
            offset: [-1, 0, 2],
            size: [1, 2, 3],
            mirror: 2,
            rotation: 3,
            metadata: "m".into(),
            integrity: 0.5,
            seed: 300,
            flags: 15,
        };
        let b = rt!(SetStructureBlockC2S, v.clone());
        assert_eq!(
            &b[8..],
            &[
                3, 1, 1, b'x', 255, 0, 2, 1, 2, 3, 2, 3, 1, b'm', 0x3f, 0, 0, 0, 0xac, 2, 15
            ]
        );
        v.integrity = f32::NAN;
        let mut dest = BytesMut::from(&b"keep"[..]);
        assert!(v.encode_body(&mut dest).is_err());
        assert_eq!(&dest[..], b"keep");
    }
    #[test]
    fn block_entity_tag() {
        let b = rt!(
            BlockEntityTagQueryC2S,
            BlockEntityTagQueryC2S {
                transaction_id: 300,
                pos: p()
            }
        );
        assert_eq!(&b[..], &[0xac, 2, 0, 0, 0, 0, 0, 0, 0, 0]);
    }
    #[test]
    fn entity_tag() {
        let b = rt!(
            EntityTagQueryC2S,
            EntityTagQueryC2S {
                transaction_id: -1,
                entity_id: 128
            }
        );
        assert_eq!(&b[..], &[0xff, 0xff, 0xff, 0xff, 0x0f, 0x80, 1]);
    }
    #[test]
    fn utf16_not_scalars() {
        let valid = "😀".repeat(192);
        let invalid = "😀".repeat(193);
        assert!(str_check(&valid, MAX_SIGN).is_ok());
        assert!(str_check(&invalid, MAX_SIGN).is_err());
        let mut b = BytesMut::new();
        {
            let mut w = PacketWriter::new(&mut b);
            put_string(&mut w, &invalid, MAX_SIGN + 2).unwrap();
        }
        assert!(string(&mut PacketReader::new(&b), MAX_SIGN).is_err());
    }
    #[test]
    fn malformed_string() {
        assert!(
            string(
                &mut PacketReader::new(&[0xff, 0xff, 0xff, 0xff, 0x0f]),
                MAX_TEXT
            )
            .is_err()
        );
        assert!(string(&mut PacketReader::new(&[2, 0xff, 0xff]), MAX_TEXT).is_err());
        assert!(string(&mut PacketReader::new(&[4, 1]), MAX_TEXT).is_err());
    }

    #[test]
    fn s11k_play_c2s_blocks_books_263_roundtrip_and_bounds() {
        // IDs from the pinned play/serverbound report and direct constructors.
        assert_eq!(
            [
                BlockEntityTagQueryC2S::PACKET_ID,
                EditBookC2S::PACKET_ID,
                EntityTagQueryC2S::PACKET_ID,
                JigsawGenerateC2S::PACKET_ID,
                SetCommandBlockC2S::PACKET_ID,
                SetCommandMinecartC2S::PACKET_ID,
                SetJigsawBlockC2S::PACKET_ID,
                SetStructureBlockC2S::PACKET_ID,
                SignUpdateC2S::PACKET_ID
            ],
            [2, 24, 25, 27, 55, 56, 59, 60, 62]
        );
        let structure = SetStructureBlockC2S {
            pos: p(),
            update_type: 3,
            mode: 1,
            name: "n".repeat(1025),
            offset: [-48, 0, 48],
            size: [0, 1, 48],
            mirror: 2,
            rotation: 3,
            metadata: "😀".repeat(64),
            integrity: 0.5,
            seed: -1,
            flags: 15,
        };
        // Name is default UTF8; data is the actual 128 UTF-16 limit.
        let wire = rt!(SetStructureBlockC2S, structure.clone());
        let mut expected = vec![0; 8];
        expected.extend_from_slice(&[3, 1, 0x81, 0x08]);
        expected.extend_from_slice(&vec![b'n'; 1025]);
        expected.extend_from_slice(&[208, 0, 48, 0, 1, 48, 2, 3, 0x80, 2]);
        expected.extend_from_slice(structure.metadata.as_bytes());
        expected.extend_from_slice(&0.5f32.to_be_bytes());
        expected.extend_from_slice(&[0xff; 9]);
        expected.extend_from_slice(&[1, 15]);
        assert_eq!(wire.as_ref(), expected.as_slice());
        let mut oversized = structure;
        oversized.metadata.push('a');
        let mut dst = BytesMut::from(&b"unchanged"[..]);
        assert!(oversized.encode_body(&mut dst).is_err());
        assert_eq!(dst.as_ref(), b"unchanged");
        let mut wrong_seed = expected[..expected.len() - 11].to_vec();
        wrong_seed.extend_from_slice(&[0x80; 9]);
        wrong_seed.extend_from_slice(&[2, 15]);
        assert!(matches!(
            SetStructureBlockC2S::decode(&mut PacketReader::new(&wrong_seed)),
            Err(ProtocolError::VarLongTooLong)
        ));
        let mut bad_tag = vec![0x80, 0x80, 0x80, 0x80, 0x10];
        bad_tag.extend_from_slice(&[0; 8]);
        assert!(matches!(
            BlockEntityTagQueryC2S::decode(&mut PacketReader::new(&bad_tag)),
            Err(ProtocolError::VarIntTooLong)
        ));
        assert!(matches!(
            EditBookC2S::decode(&mut PacketReader::new(&[
                0, 0x80, 0x80, 0x80, 0x80, 0x10, 0
            ])),
            Err(ProtocolError::VarIntTooLong)
        ));
    }
}
