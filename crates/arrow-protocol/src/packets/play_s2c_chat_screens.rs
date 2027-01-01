#![forbid(unsafe_code)]
//! Protocol-777 PLAY S2C bodies, not transport or chat/session authorization.
//! Reader is exactly one packet body, with ID/frame already removed.
//! No access to real messages/books, signing keys, or player state here.
use crate::{
    generated::packet_ids::play,
    packets::ClientboundPacket,
    packets::inventory::MountScreenOpen,
    packets::nested_codecs_verified_b::{
        FilterMaskWire, PackedMessageSignature, SignedMessageBodyPackedWire,
    },
    packets::play_s2c_combat_effects::BasicStyleWire,
    packets::play_s2c_items_trade_map::MapNameWire,
    state::ProtocolState,
    types::{
        BlockPos, DEFAULT_MAX_ARRAY_LEN, DEFAULT_MAX_STRING_CHARS, PacketReader, PacketWriter,
        ProtocolError, ProtocolResult, varint_len,
    },
};
use bytes::BytesMut;
use uuid::Uuid;
// Local safety caps, not Mojang constants (nested initializers are absent).
const MAX_BODY: usize = DEFAULT_MAX_ARRAY_LEN;
const MAX_COMPLETIONS: usize = 4096;
const MAX_UTF: usize = DEFAULT_MAX_STRING_CHARS;
const MAX_CONTAINER_COLUMNS: usize = 256;

fn bad(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn bounded(n: usize, max: usize) -> ProtocolResult<usize> {
    if n > max || n > i32::MAX as usize {
        Err(ProtocolError::LengthExceedsLimit {
            len: n,
            max: max.min(i32::MAX as usize),
        })
    } else {
        Ok(n)
    }
}
fn start(r: &PacketReader<'_>) -> ProtocolResult<()> {
    bounded(r.remaining(), MAX_BODY).map(|_| ())
}
fn end(r: &PacketReader<'_>, id: i32) -> ProtocolResult<()> {
    let remaining = r.remaining();
    if remaining != 0 {
        Err(ProtocolError::TrailingBytes {
            remaining,
            packet_id: id,
        })
    } else {
        Ok(())
    }
}
fn atomic(
    b: &mut BytesMut,
    f: impl FnOnce(&mut PacketWriter<'_>) -> ProtocolResult<()>,
) -> ProtocolResult<()> {
    let mut tmp = BytesMut::new();
    f(&mut PacketWriter::new(&mut tmp))?;
    bounded(tmp.len(), MAX_BODY)?;
    b.extend_from_slice(&tmp);
    Ok(())
}
// Strict LOCAL ingress/replay validation; Java may accept overlong VarInts.
fn varint(r: &mut PacketReader<'_>) -> ProtocolResult<i32> {
    let mut v = 0u32;
    for i in 0..5usize {
        let b = r.read_u8()?;
        if i == 4 && b & 0xf0 != 0 {
            return Err(bad("chat/screens VarInt overflow", i32::from(b)));
        }
        v |= u32::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            let v = v as i32;
            if varint_len(v) != i + 1 {
                return Err(bad("chat/screens noncanonical VarInt", v));
            }
            return Ok(v);
        }
    }
    Err(bad("chat/screens VarInt length", 5))
}
fn count(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<usize> {
    let n = varint(r)?;
    if n < 0 {
        return Err(ProtocolError::NegativeLength(n));
    }
    bounded(n as usize, max)
}
fn put_count(w: &mut PacketWriter<'_>, n: usize, max: usize) -> ProtocolResult<()> {
    w.write_varint(bounded(n, max)? as i32);
    Ok(())
}
fn utf_bound(s: &str, max: usize) -> ProtocolResult<()> {
    // Java String.length() UTF-16 code units, not Rust scalar count.
    bounded(s.len(), max.saturating_mul(3))?;
    bounded(s.encode_utf16().count(), max)?;
    Ok(())
}
fn get_utf(r: &mut PacketReader<'_>, max: usize) -> ProtocolResult<String> {
    let n = count(r, max.saturating_mul(3))?;
    let raw = r.read_bytes(n)?;
    let s = std::str::from_utf8(raw).map_err(|_| bad("chat/screens UTF-8", -1))?;
    utf_bound(s, max)?;
    Ok(s.to_owned())
}
fn put_utf(w: &mut PacketWriter<'_>, s: &str, max: usize) -> ProtocolResult<()> {
    utf_bound(s, max)?;
    w.write_string(s, max)
}
fn put_pos(w: &mut PacketWriter<'_>, pos: BlockPos) -> ProtocolResult<()> {
    // Existing BlockPos Copy+Eq derive is a compatibility assumption; fields
    // and derives omitted from current symbol list. Do not silently truncate.
    if BlockPos::unpack(pos.pack()) != pos {
        return Err(bad("packed BlockPos", -1));
    }
    w.write_block_pos(pos);
    Ok(())
}
fn columns(n: i32) -> ProtocolResult<()> {
    if n < 0 {
        return Err(ProtocolError::NegativeLength(n));
    }
    bounded(n as usize, MAX_CONTAINER_COLUMNS)?;
    Ok(())
}

// Non-wire native binding. Cache-packed signatures, registry components and
// screen leases must never be replayed across recipients/epochs. The actual
// owner authenticates this stamp; equality alone does NOT grant permission.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CodecBinding {
    pub protocol: i32,
    pub recipient: Uuid,
    pub connection_generation: u64,
    pub instance_epoch: u64,
    pub registry_epoch: u64,
    pub chat_cache_epoch: u64,
    pub native_token: u128,
}
impl CodecBinding {
    fn validate(self) -> ProtocolResult<()> {
        if self.protocol != 777
            || self.recipient.is_nil()
            || self.connection_generation == 0
            || self.instance_epoch == 0
            || self.registry_epoch == 0
            || self.native_token == 0
        {
            return Err(bad("unbound chat/screens codec", -1));
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandView {
    MainHand,
    OffHand,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignSlotView {
    Back,
    Front,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionActionView {
    Add,
    Remove,
    Set,
}
// Semantic projection ONLY: no assumption about indices' wire integer widths,
// actual field order, signature length, nullable marker or component format.
pub struct PlayerChatView {
    pub global_index: i32,
    pub sender: Uuid,
    pub index: i32,
    pub signature_present: bool,
    pub unsigned_content_present: bool,
}

// CustomChatCompletions.Action.<clinit> ADD=0, REMOVE=1, SET=2;
// idMapper uses VarInt. Packet composite Action then list of STRING_UTF8.
pub struct ClientboundCustomChatCompletions {
    action: CompletionActionView,
    entries: Vec<String>,
}
impl ClientboundCustomChatCompletions {
    fn validate(entries: &[String]) -> ProtocolResult<()> {
        bounded(entries.len(), MAX_COMPLETIONS)?;
        let mut total = 1 + varint_len(entries.len() as i32);
        for e in entries {
            utf_bound(e, MAX_UTF)?;
            total = total
                .checked_add(varint_len(e.len() as i32))
                .and_then(|n| n.checked_add(e.len()))
                .ok_or_else(|| bad("completion list bytes", -1))?;
            bounded(total, MAX_BODY)?;
        }
        Ok(())
    }
    pub fn new(action: CompletionActionView, entries: Vec<String>) -> ProtocolResult<Self> {
        Self::validate(&entries)?;
        Ok(Self { action, entries })
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let action = match varint(r)? {
            0 => CompletionActionView::Add,
            1 => CompletionActionView::Remove,
            2 => CompletionActionView::Set,
            v => return Err(bad("chat completion action", v)),
        };
        let n = count(r, MAX_COMPLETIONS)?;
        bounded(n, r.remaining())?;
        let mut entries = Vec::with_capacity(n.min(256));
        for _ in 0..n {
            entries.push(get_utf(r, MAX_UTF)?);
        }
        end(r, Self::PACKET_ID)?;
        Self::new(action, entries)
    }
    pub fn action(&self) -> CompletionActionView {
        self.action
    }
    pub fn entries(&self) -> &[String] {
        &self.entries
    }
}
impl ClientboundPacket for ClientboundCustomChatCompletions {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::CUSTOM_CHAT_COMPLETIONS;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        Self::validate(&self.entries)?;
        atomic(b, |w| {
            w.write_varint(match self.action {
                CompletionActionView::Add => 0,
                CompletionActionView::Remove => 1,
                CompletionActionView::Set => 2,
            });
            put_count(w, self.entries.len(), MAX_COMPLETIONS)?;
            for e in &self.entries {
                put_utf(w, e, MAX_UTF)?;
            }
            Ok(())
        })
    }
}

pub struct ClientboundDeleteChat {
    pub message_signature: PackedMessageSignature,
}
impl ClientboundDeleteChat {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let message_signature = PackedMessageSignature::read_from(r)?;
        end(r, Self::PACKET_ID)?;
        Ok(Self { message_signature })
    }
}
impl ClientboundPacket for ClientboundDeleteChat {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::DELETE_CHAT;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        // The caller must resolve the cache in the real recipient/session
        // before an ordered send; this method does not authenticate it.
        atomic(b, |w| self.message_signature.put(w))
    }
}

// ClientboundPlayerChat.<clinit> @0 VAR_INT global index, @8 UUID,
// @16 VAR_INT index, @24 optional fixed signature, @42 SignedMessageBody,
// @50 trusted optional Component, @58 FilterMask, @66 ChatType.Bound.
// ChatType.Bound = Holder<ChatType>, name Component, optional target Component.
// Shared concrete text Component and noninteractive Style branches are
// supported. Registry-dependent content, hover/click and unsupported
// style fields fail closed rather than consuming unvalidated nested bytes.
fn strict_bool(r: &mut PacketReader<'_>) -> ProtocolResult<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        v => Err(bad("chat boolean", i32::from(v))),
    }
}
fn read_optional_literal(r: &mut PacketReader<'_>) -> ProtocolResult<Option<MapNameWire>> {
    if strict_bool(r)? {
        Ok(Some(MapNameWire::read_literal(r)?))
    } else {
        Ok(None)
    }
}
fn put_optional_literal(w: &mut PacketWriter<'_>, v: &Option<MapNameWire>) -> ProtocolResult<()> {
    w.write_bool(v.is_some());
    if let Some(v) = v {
        v.put_literal(w)?;
    }
    Ok(())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatParameter {
    Sender,
    Target,
    Content,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatDecorationWire {
    pub translation_key: String,
    pub parameters: Vec<ChatParameter>,
}
impl ChatDecorationWire {
    // ChatTypeDecoration: STRING_UTF8, list Parameter (SENDER=0,
    // TARGET=1, CONTENT=2), Style.Serializer.TRUSTED_STREAM_CODEC.
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<(Self, BasicStyleWire)> {
        let translation_key = get_utf(r, MAX_UTF)?;
        let n = count(r, MAX_COMPLETIONS)?;
        bounded(n, r.remaining())?;
        let mut parameters = Vec::with_capacity(n.min(32));
        for _ in 0..n {
            parameters.push(match varint(r)? {
                0 => ChatParameter::Sender,
                1 => ChatParameter::Target,
                2 => ChatParameter::Content,
                v => return Err(bad("chat decoration parameter", v)),
            });
        }
        let style = BasicStyleWire::read_embedded(r)?;
        Ok((
            Self {
                translation_key,
                parameters,
            },
            style,
        ))
    }
    fn put(&self, w: &mut PacketWriter<'_>, style: Option<&BasicStyleWire>) -> ProtocolResult<()> {
        put_utf(w, &self.translation_key, MAX_UTF)?;
        put_count(w, self.parameters.len(), MAX_COMPLETIONS)?;
        for p in &self.parameters {
            w.write_varint(match p {
                ChatParameter::Sender => 0,
                ChatParameter::Target => 1,
                ChatParameter::Content => 2,
            });
        }
        if let Some(style) = style {
            style.put(w);
        } else {
            w.write_slice(&[10, 0]);
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatTypeWire {
    Reference(i32),
    Direct {
        chat: ChatDecorationWire,
        narration: ChatDecorationWire,
    },
    DirectStyled {
        chat: ChatDecorationWire,
        chat_style: Box<BasicStyleWire>,
        narration: ChatDecorationWire,
        narration_style: Box<BasicStyleWire>,
    },
}
impl ChatTypeWire {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        match varint(r)? {
            0 => {
                let (chat, chat_style) = ChatDecorationWire::read(r)?;
                let (narration, narration_style) = ChatDecorationWire::read(r)?;
                if chat_style.is_default() && narration_style.is_default() {
                    Ok(Self::Direct { chat, narration })
                } else {
                    Ok(Self::DirectStyled {
                        chat,
                        chat_style: Box::new(chat_style),
                        narration,
                        narration_style: Box::new(narration_style),
                    })
                }
            }
            v if v > 0 => Ok(Self::Reference(v - 1)),
            v => Err(bad("chat type holder", v)),
        }
    }
    fn put(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        match self {
            Self::Reference(id) => {
                let checked = id
                    .checked_add(1)
                    .filter(|x| *x > 0)
                    .ok_or_else(|| bad("chat type id", *id))?;
                w.write_varint(checked);
            }
            Self::Direct { chat, narration } => {
                w.write_varint(0);
                chat.put(w, None)?;
                narration.put(w, None)?;
            }
            Self::DirectStyled {
                chat,
                chat_style,
                narration,
                narration_style,
            } => {
                w.write_varint(0);
                chat.put(w, Some(chat_style.as_ref()))?;
                narration.put(w, Some(narration_style.as_ref()))?;
            }
        }
        Ok(())
    }
}
pub struct ClientboundPlayerChat {
    pub global_index: i32,
    pub sender: Uuid,
    pub index: i32,
    pub signature: Option<Box<[u8; 256]>>,
    pub signed_body: SignedMessageBodyPackedWire,
    pub unsigned_content: Option<MapNameWire>,
    pub filter: FilterMaskWire,
    pub chat_type: ChatTypeWire,
    pub name: MapNameWire,
    pub target_name: Option<MapNameWire>,
}
impl ClientboundPlayerChat {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let global_index = varint(r)?;
        let sender = r.read_uuid()?;
        let index = varint(r)?;
        let signature = if strict_bool(r)? {
            let bytes: [u8; 256] = r
                .read_bytes(256)?
                .try_into()
                .map_err(|_| bad("chat signature length", -1))?;
            Some(Box::new(bytes))
        } else {
            None
        };
        let signed_body = SignedMessageBodyPackedWire::read_from(r)?;
        let unsigned_content = read_optional_literal(r)?;
        let filter = FilterMaskWire::read_from(r)?;
        let chat_type = ChatTypeWire::read(r)?;
        let name = MapNameWire::read_literal(r)?;
        let target_name = read_optional_literal(r)?;
        end(r, Self::PACKET_ID)?;
        Ok(Self {
            global_index,
            sender,
            index,
            signature,
            signed_body,
            unsigned_content,
            filter,
            chat_type,
            name,
            target_name,
        })
    }
    pub fn view(&self) -> PlayerChatView {
        PlayerChatView {
            global_index: self.global_index,
            sender: self.sender,
            index: self.index,
            signature_present: self.signature.is_some(),
            unsigned_content_present: self.unsigned_content.is_some(),
        }
    }
    // Optional native publication guard; it is not a signature verification
    // or receipt. The real owner supplies and authenticates both stamps.
    pub fn encode_bound(
        &self,
        expected: CodecBinding,
        current: CodecBinding,
        out: &mut BytesMut,
    ) -> ProtocolResult<()> {
        expected.validate()?;
        current.validate()?;
        if expected != current || expected.chat_cache_epoch == 0 {
            return Err(bad("stale chat/screens binding", -1));
        }
        self.encode(out)
    }
}
impl ClientboundPacket for ClientboundPlayerChat {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::PLAYER_CHAT;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            w.write_varint(self.global_index);
            w.write_uuid(&self.sender);
            w.write_varint(self.index);
            w.write_bool(self.signature.is_some());
            if let Some(bytes) = &self.signature {
                w.write_slice(bytes.as_ref());
            }
            self.signed_body.put(w)?;
            put_optional_literal(w, &self.unsigned_content)?;
            self.filter.put(w)?;
            self.chat_type.put(w)?;
            self.name.put_literal(w)?;
            put_optional_literal(w, &self.target_name)
        })
    }
}
// Same packet ID and actual codec as inventory::MountScreenOpen.
// Keep a checked wrapper (not a duplicate ClientboundPacket binding).
pub struct ClientboundMountScreenOpen {
    pub container_id: i32,
    pub inventory_columns: i32,
    pub entity_id: i32,
}
impl ClientboundMountScreenOpen {
    pub const PACKET_ID: i32 = MountScreenOpen::PACKET_ID;
    pub fn new(container_id: i32, inventory_columns: i32, entity_id: i32) -> ProtocolResult<Self> {
        columns(inventory_columns)?;
        Ok(Self {
            container_id,
            inventory_columns,
            entity_id,
        })
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let container_id = varint(r)?;
        let inventory_columns = varint(r)?;
        let entity_id = r.read_i32()?;
        end(r, Self::PACKET_ID)?;
        Self::new(container_id, inventory_columns, entity_id)
    }
    pub fn container_id(&self) -> i32 {
        self.container_id
    }
    pub fn to_mount_screen_open(&self) -> MountScreenOpen {
        MountScreenOpen {
            container_id: self.container_id,
            inventory_columns: self.inventory_columns,
            entity_id: self.entity_id,
        }
    }
    pub fn encode_body(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        columns(self.inventory_columns)?;
        self.to_mount_screen_open().encode(b)
    }
}

// InteractionHand and SignTextSlot.<clinit> idMapper VarInt:
// MAIN_HAND/BACK=0, OFF_HAND/FRONT=1. No book contents or sign text.
pub struct ClientboundOpenBook {
    pub hand: HandView,
}
impl ClientboundOpenBook {
    pub fn hand(&self) -> HandView {
        self.hand
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let hand = match varint(r)? {
            0 => HandView::MainHand,
            1 => HandView::OffHand,
            v => return Err(bad("interaction hand", v)),
        };
        end(r, Self::PACKET_ID)?;
        Ok(Self { hand })
    }
}
impl ClientboundPacket for ClientboundOpenBook {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::OPEN_BOOK;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            w.write_varint(match self.hand {
                HandView::MainHand => 0,
                HandView::OffHand => 1,
            });
            Ok(())
        })
    }
}

pub struct ClientboundOpenSignEditor {
    pub pos: BlockPos,
    pub slot: SignSlotView,
}
impl ClientboundOpenSignEditor {
    pub fn slot(&self) -> SignSlotView {
        self.slot
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        start(r)?;
        let pos = r.read_block_pos()?;
        let slot = match varint(r)? {
            0 => SignSlotView::Back,
            1 => SignSlotView::Front,
            v => return Err(bad("sign text slot", v)),
        };
        end(r, Self::PACKET_ID)?;
        Ok(Self { pos, slot })
    }
}
impl ClientboundPacket for ClientboundOpenSignEditor {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::OPEN_SIGN_EDITOR;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        atomic(b, |w| {
            put_pos(w, self.pos)?;
            w.write_varint(match self.slot {
                SignSlotView::Back => 0,
                SignSlotView::Front => 1,
            });
            Ok(())
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn stamp() -> CodecBinding {
        CodecBinding {
            protocol: 777,
            recipient: Uuid::from_u128(1),
            connection_generation: 2,
            instance_epoch: 3,
            registry_epoch: 4,
            chat_cache_epoch: 5,
            native_token: 6,
        }
    }
    fn encode(p: &impl ClientboundPacket) -> BytesMut {
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        b
    }
    #[test]
    fn custom_chat_completions() {
        for (action, id) in [
            (CompletionActionView::Add, 0),
            (CompletionActionView::Remove, 1),
            (CompletionActionView::Set, 2),
        ] {
            let p =
                ClientboundCustomChatCompletions::new(action, vec!["x".into(), "\u{1f642}".into()])
                    .unwrap();
            let b = encode(&p);
            assert_eq!(&b[..], &[id, 2, 1, b'x', 4, 0xf0, 0x9f, 0x99, 0x82]);
            let q =
                ClientboundCustomChatCompletions::decode_body(&mut PacketReader::new(&b)).unwrap();
            assert_eq!(q.action(), action);
            assert_eq!(q.entries(), p.entries());
            assert_eq!(encode(&q), b);
            for cut in 0..b.len() {
                assert!(
                    ClientboundCustomChatCompletions::decode_body(&mut PacketReader::new(
                        &b[..cut]
                    ))
                    .is_err()
                );
            }
        }
        assert!(
            ClientboundCustomChatCompletions::decode_body(&mut PacketReader::new(&[3, 0])).is_err()
        );
    }
    #[test]
    fn delete_chat_packed_wire() {
        for (signature, expected) in [
            (PackedMessageSignature::Cached(0), vec![1]),
            (PackedMessageSignature::Cached(127), vec![0x80, 1]),
            (PackedMessageSignature::Full(Box::new([0xAB; 256])), {
                let mut b = vec![0];
                b.extend_from_slice(&[0xAB; 256]);
                b
            }),
        ] {
            let p = ClientboundDeleteChat {
                message_signature: signature,
            };
            let b = encode(&p);
            assert_eq!(&b[..], &expected);
            let q = ClientboundDeleteChat::decode_body(&mut PacketReader::new(&b)).unwrap();
            assert!(q.message_signature == p.message_signature);
            for cut in 0..b.len() {
                assert!(
                    ClientboundDeleteChat::decode_body(&mut PacketReader::new(&b[..cut])).is_err()
                );
            }
            let mut trailing = b.clone();
            trailing.extend_from_slice(&[0]);
            assert!(ClientboundDeleteChat::decode_body(&mut PacketReader::new(&trailing)).is_err());
        }
        assert!(ClientboundDeleteChat::decode_body(&mut PacketReader::new(&[0x81, 1])).is_err());
    }
    fn player_chat() -> ClientboundPlayerChat {
        ClientboundPlayerChat {
            global_index: 7,
            sender: Uuid::from_u128(2),
            index: 3,
            signature: None,
            signed_body: SignedMessageBodyPackedWire {
                content: "x".into(),
                timestamp_millis: 123,
                salt: 9,
                last_seen: vec![PackedMessageSignature::Cached(0)],
            },
            unsigned_content: None,
            filter: FilterMaskWire::PassThrough,
            chat_type: ChatTypeWire::Reference(0),
            name: MapNameWire::literal("n").unwrap(),
            target_name: None,
        }
    }
    #[test]
    fn player_chat_literal_reference() {
        let p = player_chat();
        let b = encode(&p);
        assert_eq!(
            &b[..],
            &[
                7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 3, 0, 1, b'x', 0, 0, 0, 0, 0, 0,
                0, 123, 0, 0, 0, 0, 0, 0, 0, 9, 1, 1, 0, 0, 1, 8, 0, 1, b'n', 0
            ]
        );
        let q = ClientboundPlayerChat::decode_body(&mut PacketReader::new(&b)).unwrap();
        assert_eq!(encode(&q), b);
        assert_eq!(q.view().global_index, 7);
        for cut in 0..b.len() {
            assert!(ClientboundPlayerChat::decode_body(&mut PacketReader::new(&b[..cut])).is_err());
        }
    }
    #[test]
    fn player_chat_full_signature_optional_and_direct() {
        let mut p = player_chat();
        p.signature = Some(Box::new([0xA5; 256]));
        p.unsigned_content = Some(MapNameWire::literal("u").unwrap());
        p.target_name = Some(MapNameWire::literal("t").unwrap());
        p.filter = FilterMaskWire::PartiallyFiltered(vec![1]);
        let d = ChatDecorationWire {
            translation_key: "chat.type.text".into(),
            parameters: vec![ChatParameter::Sender, ChatParameter::Content],
        };
        p.chat_type = ChatTypeWire::Direct {
            chat: d.clone(),
            narration: d,
        };
        let b = encode(&p);
        let q = ClientboundPlayerChat::decode_body(&mut PacketReader::new(&b)).unwrap();
        assert!(q.view().signature_present && q.view().unsigned_content_present);
        assert_eq!(encode(&q), b);
    }
    #[test]
    fn mount_screen_mixed_int() {
        let p = ClientboundMountScreenOpen::new(300, 128, -2).unwrap();
        let mut b = BytesMut::new();
        p.encode_body(&mut b).unwrap();
        assert_eq!(&b[..], &[0xac, 2, 0x80, 1, 0xff, 0xff, 0xff, 0xfe]);
        let q = ClientboundMountScreenOpen::decode_body(&mut PacketReader::new(&b)).unwrap();
        assert_eq!(q.to_mount_screen_open(), p.to_mount_screen_open());
        for cut in 0..b.len() {
            assert!(
                ClientboundMountScreenOpen::decode_body(&mut PacketReader::new(&b[..cut])).is_err()
            );
        }
    }
    #[test]
    fn open_book_hand() {
        for (hand, id) in [(HandView::MainHand, 0), (HandView::OffHand, 1)] {
            let b = encode(&ClientboundOpenBook { hand });
            assert_eq!(&b[..], &[id]);
            assert_eq!(
                ClientboundOpenBook::decode_body(&mut PacketReader::new(&b))
                    .unwrap()
                    .hand(),
                hand
            );
        }
        assert!(ClientboundOpenBook::decode_body(&mut PacketReader::new(&[2])).is_err());
        assert!(ClientboundOpenBook::decode_body(&mut PacketReader::new(&[])).is_err());
    }
    #[test]
    fn open_sign_editor_slot() {
        for (slot, id) in [(SignSlotView::Back, 0), (SignSlotView::Front, 1)] {
            let p = ClientboundOpenSignEditor {
                pos: BlockPos::new(0, 0, 0),
                slot,
            };
            let b = encode(&p);
            assert_eq!(&b[..], &[0, 0, 0, 0, 0, 0, 0, 0, id]);
            assert_eq!(
                ClientboundOpenSignEditor::decode_body(&mut PacketReader::new(&b))
                    .unwrap()
                    .slot(),
                slot
            );
            for cut in 0..b.len() {
                assert!(
                    ClientboundOpenSignEditor::decode_body(&mut PacketReader::new(&b[..cut]))
                        .is_err()
                );
            }
        }
        assert!(
            ClientboundOpenSignEditor::decode_body(&mut PacketReader::new(&[
                0, 0, 0, 0, 0, 0, 0, 0, 2
            ]))
            .is_err()
        );
    }
    #[test]
    fn stale_binding_no_partial() {
        let p = player_chat();
        let mut stale = stamp();
        stale.chat_cache_epoch += 1;
        let mut out = BytesMut::from(&b"prefix"[..]);
        assert!(p.encode_bound(stamp(), stale, &mut out).is_err());
        assert_eq!(&out[..], b"prefix");
    }
    #[test]
    fn reject_bad_count_and_utf() {
        let bad_count = [0, 0xff, 0xff, 0xff, 0xff, 0x0f];
        assert!(
            ClientboundCustomChatCompletions::decode_body(&mut PacketReader::new(&bad_count))
                .is_err()
        );
        assert!(
            ClientboundCustomChatCompletions::new(
                CompletionActionView::Add,
                vec!["🙂".repeat(MAX_UTF / 2 + 1)]
            )
            .is_err()
        );
    }
    #[test]
    fn reject_trailing_and_columns() {
        assert!(ClientboundOpenBook::decode_body(&mut PacketReader::new(&[0, 0])).is_err());
        assert!(ClientboundMountScreenOpen::new(1, -1, 2).is_err());
        let mut b = encode(&player_chat());
        b.extend_from_slice(&[0]);
        assert!(ClientboundPlayerChat::decode_body(&mut PacketReader::new(&b)).is_err());
    }
}

#[cfg(test)]
mod s8i_chat_common_tests {
    use super::*;
    use crate::packets::play_s2c_common_links::{ClientboundCustomPayload, ClientboundServerData};
    use crate::types::Identifier;

    #[test]
    fn s8i_play_s2c_chat_screens_and_common_links_263_roundtrip() {
        let style = b"\x0a\x08\x00\x05color\x00\x03red\x01\x00\x04bold\x01\x00";
        let chat_style = BasicStyleWire::from_style_bytes(style).unwrap();
        let default_style = BasicStyleWire::from_style_bytes(&[10, 0]).unwrap();
        let rich = b"\x0a\x08\x00\x04text\x00\x01A\x01\x00\x04bold\x01\x00";
        let name = MapNameWire::from_text_bytes(rich).unwrap();
        let deco = ChatDecorationWire {
            translation_key: "chat.type.text".into(),
            parameters: vec![ChatParameter::Sender, ChatParameter::Content],
        };
        let p = ClientboundPlayerChat {
            global_index: 7,
            sender: Uuid::from_u128(2),
            index: 3,
            signature: None,
            signed_body: SignedMessageBodyPackedWire {
                content: "x".into(),
                timestamp_millis: 123,
                salt: 9,
                last_seen: Vec::new(),
            },
            unsigned_content: Some(name.clone()),
            filter: FilterMaskWire::PassThrough,
            chat_type: ChatTypeWire::DirectStyled {
                chat: deco.clone(),
                chat_style: Box::new(chat_style),
                narration: deco,
                narration_style: Box::new(default_style),
            },
            name: name.clone(),
            target_name: Some(MapNameWire::literal("target").unwrap()),
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        let q = ClientboundPlayerChat::decode_body(&mut PacketReader::new(&b)).unwrap();
        assert_eq!(q.chat_type, p.chat_type);
        assert_eq!(q.name.as_bytes(), rich);
        assert_eq!(q.unsigned_content.as_ref().unwrap().as_bytes(), rich);
        let mut again = BytesMut::new();
        q.encode(&mut again).unwrap();
        assert_eq!(b, again);
        for cut in 0..b.len() {
            assert!(ClientboundPlayerChat::decode_body(&mut PacketReader::new(&b[..cut])).is_err());
        }
        assert_eq!(ClientboundPlayerChat::PACKET_ID, 66);

        let brand = ClientboundCustomPayload {
            channel: Identifier::minecraft("brand").unwrap(),
            data: b"\x05arrow".to_vec(),
        };
        let mut bytes = BytesMut::new();
        brand.encode(&mut bytes).unwrap();
        assert_eq!(&bytes[..], b"\x0fminecraft:brand\x05arrow");
        let got = ClientboundCustomPayload::decode_body(&mut PacketReader::new(&bytes)).unwrap();
        assert_eq!(got.channel, brand.channel);
        assert_eq!(got.data, brand.data);
        let invalid = ClientboundCustomPayload {
            channel: brand.channel,
            data: vec![0, 1],
        };
        let mut untouched = BytesMut::from(&b"old"[..]);
        assert!(invalid.encode(&mut untouched).is_err());
        assert_eq!(&untouched[..], b"old");
        assert!(
            ClientboundCustomPayload::decode_body(&mut PacketReader::new(
                b"\x0fminecraft:brand\x00\x01"
            ))
            .is_err()
        );
        let motd = ClientboundServerData {
            motd: name,
            icon_bytes: Some(vec![1, 2]),
        };
        let mut b = BytesMut::new();
        motd.encode(&mut b).unwrap();
        assert_eq!(&b[..rich.len()], rich);
        assert_eq!(&b[rich.len()..], &[1, 2, 1, 2]);
        let got = ClientboundServerData::decode_body(&mut PacketReader::new(&b)).unwrap();
        assert_eq!(got.encoded_motd(), rich);
        assert_eq!(got.icon_bytes(), Some(&[1, 2][..]));
    }
}
