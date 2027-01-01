#![forbid(unsafe_code)]
//! MC 26.3, protocol 777: packet bodies, not frame/packet-ID prefixes.
//! All nine STREAM_CODEC / read-write pairs re-audited against pinned
//! nested server-26.3.jar SHA256 a362163eec5d1612d520772bc16e5b39c09e3b234fdc045f56bf544284ee8ae6.
//! Verified FriendlyByteBuf CONTAINER_ID VarInt, RecipeDisplayId VarInt,
//! RecipeBookType ordinals, MobEffect holderRegistry via optional bool + registry VarInt.
//! No inventory changes here. All signed indices are untrusted wire values,
//! never proof of a current container, slot, selected offer or recipe.
//! Native handler must check generation/owner/current menu/revision/registry,
//! capacities, permissions and exact cursor/held ItemStack components before
//! committing. No HashedStack or DataComponentPatch fields occur in these
//! nine bodies; do not append or infer those from container_click.
//! Some earlier drafts cover the same IDs. Dispatcher must use one canonical
//! definition for each ID; registering this module is a separate native step.
use crate::generated::packet_ids::play;
use crate::packets::ServerboundPacket;
use crate::state::ProtocolState;
use crate::types::{
    DEFAULT_MAX_STRING_CHARS, PacketReader, PacketWriter, ProtocolError, ProtocolResult,
};
use bytes::BytesMut;

const MAX_UTF16: usize = DEFAULT_MAX_STRING_CHARS;
const MAX_UTF8_BYTES: usize = MAX_UTF16 * 3;

fn bad(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn trailing<T: ServerboundPacket>(r: &PacketReader<'_>) -> ProtocolResult<()> {
    if r.is_empty() {
        Ok(())
    } else {
        Err(ProtocolError::TrailingBytes {
            packet_id: T::PACKET_ID,
            remaining: r.remaining(),
        })
    }
}
// This accepts bounded nonminimal VarInts too, but refuses loss of high bits
// in byte five. Java-produced canonical signed i32, including -1, is supported.
fn read_vi(r: &mut PacketReader<'_>) -> ProtocolResult<i32> {
    let mut bits = 0u32;
    for i in 0..5 {
        let b = r.read_u8()?;
        if i == 4 && b & 0xf0 != 0 {
            return Err(ProtocolError::VarIntTooLong);
        }
        bits |= u32::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Ok(bits as i32);
        }
    }
    Err(ProtocolError::VarIntTooLong)
}
fn nonnegative(v: i32, kind: &'static str) -> ProtocolResult<i32> {
    if v < 0 { Err(bad(kind, v)) } else { Ok(v) }
}
fn selected(v: i32) -> ProtocolResult<i32> {
    if v < -1 {
        Err(bad("bundle selected item index", v))
    } else {
        Ok(v)
    }
}
// Canonical boolean guard: reject noncanonical bytes rather than treating
// every nonzero as true. This is a deliberate malformed-input restriction.
fn read_bool(r: &mut PacketReader<'_>) -> ProtocolResult<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        n => Err(bad("boolean", i32::from(n))),
    }
}
fn utf_length(s: &str) -> ProtocolResult<()> {
    if s.len() > MAX_UTF8_BYTES {
        return Err(ProtocolError::StringTooLong {
            len: s.len(),
            max: MAX_UTF8_BYTES,
            max_chars: MAX_UTF16,
        });
    }
    let n = s.encode_utf16().count();
    if n > MAX_UTF16 {
        return Err(ProtocolError::StringTooLong {
            len: n,
            max: MAX_UTF16,
            max_chars: MAX_UTF16,
        });
    }
    Ok(())
}
fn read_utf(r: &mut PacketReader<'_>) -> ProtocolResult<String> {
    let n = read_vi(r)?;
    let n = usize::try_from(n).map_err(|_| ProtocolError::NegativeLength(n))?;
    if n > MAX_UTF8_BYTES {
        return Err(ProtocolError::StringTooLong {
            len: n,
            max: MAX_UTF8_BYTES,
            max_chars: MAX_UTF16,
        });
    }
    let s = std::str::from_utf8(r.read_bytes(n)?)?;
    utf_length(s)?;
    Ok(s.to_owned())
}
fn write_utf(w: &mut PacketWriter<'_>, s: &str) -> ProtocolResult<()> {
    utf_length(s)?;
    w.write_varint(s.len() as i32);
    w.write_slice(s.as_bytes());
    Ok(())
}
// Official ServerboundSetBeaconPacket + MobEffect.STREAM_CODEC:
// separate optional bool, then holderRegistry VarInt entry ID. NOT 0/ID+1
// OPTIONAL_VAR_INT. Do not resolve effects using an enum ordinal table.
fn read_holder(r: &mut PacketReader<'_>) -> ProtocolResult<Option<i32>> {
    if read_bool(r)? {
        Ok(Some(nonnegative(read_vi(r)?, "mob effect registry id")?))
    } else {
        Ok(None)
    }
}
fn write_holder(w: &mut PacketWriter<'_>, x: Option<i32>) -> ProtocolResult<()> {
    w.write_bool(x.is_some());
    if let Some(id) = x {
        w.write_varint(nonnegative(id, "mob effect registry id")?);
    }
    Ok(())
}
// This trait is only a local body implementation detail. C2S encode is
// exposed for roundtrip fixtures/tools, not as a ClientboundPacket.
trait Body: Sized {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self>;
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()>;
}
/// id 3, ServerboundSelectBundleItemPacket: slotId, selectedItemIndex.
/// The supplied constructor rejects selectedItemIndex < -1. The slotId
/// itself is a signed VarInt here; the owner must validate actual slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleItemSelectedC2S {
    pub slot_id: i32,
    pub selected_item_index: i32,
}
impl Body for BundleItemSelectedC2S {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            slot_id: read_vi(r)?,
            selected_item_index: selected(read_vi(r)?)?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(self.slot_id);
        w.write_varint(selected(self.selected_item_index)?);
        Ok(())
    }
}
impl ServerboundPacket for BundleItemSelectedC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::BUNDLE_ITEM_SELECTED;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        trailing::<Self>(r)?;
        Ok(p)
    }
}
impl BundleItemSelectedC2S {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut body = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut body))?;
        buf.extend_from_slice(&body);
        Ok(())
    }
}

/// id 17, CONTAINER_ID then VAR_INT. No legacy unsigned-byte container ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerButtonClickC2S {
    pub container_id: i32,
    pub button_id: i32,
}
impl Body for ContainerButtonClickC2S {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            container_id: read_vi(r)?,
            button_id: read_vi(r)?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(self.container_id);
        w.write_varint(self.button_id);
        Ok(())
    }
}
impl ServerboundPacket for ContainerButtonClickC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CONTAINER_BUTTON_CLICK;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        trailing::<Self>(r)?;
        Ok(p)
    }
}
impl ContainerButtonClickC2S {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut body = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut body))?;
        buf.extend_from_slice(&body);
        Ok(())
    }
}

/// id 20, slot first, followed by container, then boolean.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerSlotStateChangedC2S {
    pub slot_id: i32,
    pub container_id: i32,
    pub new_state: bool,
}
impl Body for ContainerSlotStateChangedC2S {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            slot_id: read_vi(r)?,
            container_id: read_vi(r)?,
            new_state: read_bool(r)?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(self.slot_id);
        w.write_varint(self.container_id);
        w.write_bool(self.new_state);
        Ok(())
    }
}
impl ServerboundPacket for ContainerSlotStateChangedC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::CONTAINER_SLOT_STATE_CHANGED;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        trailing::<Self>(r)?;
        Ok(p)
    }
}
impl ContainerSlotStateChangedC2S {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut body = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut body))?;
        buf.extend_from_slice(&body);
        Ok(())
    }
}

/// id 39, CONTAINER_ID, RecipeDisplayId.STREAM_CODEC, BOOL.
/// This is a connection recipe-display registry ID, not an item/name ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaceRecipeC2S {
    pub container_id: i32,
    pub recipe_display_id: i32,
    pub use_max_items: bool,
}
impl Body for PlaceRecipeC2S {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            container_id: read_vi(r)?,
            recipe_display_id: nonnegative(read_vi(r)?, "recipe display id")?,
            use_max_items: read_bool(r)?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(self.container_id);
        w.write_varint(nonnegative(self.recipe_display_id, "recipe display id")?);
        w.write_bool(self.use_max_items);
        Ok(())
    }
}
impl ServerboundPacket for PlaceRecipeC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::PLACE_RECIPE;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        trailing::<Self>(r)?;
        Ok(p)
    }
}
impl PlaceRecipeC2S {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut body = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut body))?;
        buf.extend_from_slice(&body);
        Ok(())
    }
}

/// Exact RecipeBookType.<clinit> ordinal table in the pinned 26.3 JAR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum RecipeBookType {
    Crafting = 0,
    Furnace = 1,
    BlastFurnace = 2,
    Smoker = 3,
}
impl RecipeBookType {
    pub fn from_wire(id: i32) -> ProtocolResult<Self> {
        match id {
            0 => Ok(Self::Crafting),
            1 => Ok(Self::Furnace),
            2 => Ok(Self::BlastFurnace),
            3 => Ok(Self::Smoker),
            n => Err(bad("recipe book type", n)),
        }
    }
}
/// id 47, FriendlyByteBuf.readEnum then two readBoolean calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecipeBookChangeSettingsC2S {
    pub book_type: RecipeBookType,
    pub is_open: bool,
    pub is_filtering: bool,
}
impl Body for RecipeBookChangeSettingsC2S {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            book_type: RecipeBookType::from_wire(read_vi(r)?)?,
            is_open: read_bool(r)?,
            is_filtering: read_bool(r)?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(self.book_type as i32);
        w.write_bool(self.is_open);
        w.write_bool(self.is_filtering);
        Ok(())
    }
}
impl ServerboundPacket for RecipeBookChangeSettingsC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::RECIPE_BOOK_CHANGE_SETTINGS;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        trailing::<Self>(r)?;
        Ok(p)
    }
}
impl RecipeBookChangeSettingsC2S {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut body = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut body))?;
        buf.extend_from_slice(&body);
        Ok(())
    }
}

/// id 48, RecipeDisplayId only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecipeBookSeenRecipeC2S {
    pub recipe_display_id: i32,
}
impl Body for RecipeBookSeenRecipeC2S {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            recipe_display_id: nonnegative(read_vi(r)?, "recipe display id")?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(nonnegative(self.recipe_display_id, "recipe display id")?);
        Ok(())
    }
}
impl ServerboundPacket for RecipeBookSeenRecipeC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::RECIPE_BOOK_SEEN_RECIPE;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        trailing::<Self>(r)?;
        Ok(p)
    }
}
impl RecipeBookSeenRecipeC2S {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut body = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut body))?;
        buf.extend_from_slice(&body);
        Ok(())
    }
}

/// id 49. Current javap uses no-argument readUtf()/writeUtf(String), not
/// the 50-character constrained UTF codec in an earlier task summary.
/// The native anvil's rename policy (including its own length/filtering)
/// is separate from this default wire string limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameItemC2S {
    pub name: String,
}
impl Body for RenameItemC2S {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self { name: read_utf(r)? })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        write_utf(w, &self.name)
    }
}
impl ServerboundPacket for RenameItemC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::RENAME_ITEM;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        trailing::<Self>(r)?;
        Ok(p)
    }
}
impl RenameItemC2S {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut body = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut body))?;
        buf.extend_from_slice(&body);
        Ok(())
    }
}

/// id 52, signed VarInt item index in current bytecode. No trade execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectTradeC2S {
    pub selected_slot: i32,
}
impl Body for SelectTradeC2S {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            selected_slot: read_vi(r)?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(self.selected_slot);
        Ok(())
    }
}
impl ServerboundPacket for SelectTradeC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::SELECT_TRADE;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        trailing::<Self>(r)?;
        Ok(p)
    }
}
impl SelectTradeC2S {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut body = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut body))?;
        buf.extend_from_slice(&body);
        Ok(())
    }
}

/// id 53, primary optional holder then secondary optional holder.
/// The registry-aware native handler must confirm both IDs were registered
/// in *this* connection epoch, valid for current level and permitted payment.
/// Registry IDs do not permit direct/inline MobEffect definitions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetBeaconC2S {
    pub primary_effect_id: Option<i32>,
    pub secondary_effect_id: Option<i32>,
}
impl Body for SetBeaconC2S {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            primary_effect_id: read_holder(r)?,
            secondary_effect_id: read_holder(r)?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        write_holder(w, self.primary_effect_id)?;
        write_holder(w, self.secondary_effect_id)
    }
}
impl ServerboundPacket for SetBeaconC2S {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::serverbound::SET_BEACON;
    fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let p = <Self as Body>::read(r)?;
        trailing::<Self>(r)?;
        Ok(p)
    }
}
impl SetBeaconC2S {
    pub fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut body = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut body))?;
        buf.extend_from_slice(&body);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // These are expected bytes from the supplied field order, not
    // independently captured network/JAR bytes. No actual tests run here.
    macro_rules! rt {
        ($t:ty,$v:expr,$bytes:expr) => {
            let value: $t = $v;
            let mut b = BytesMut::new();
            value.encode(&mut b).unwrap();
            assert_eq!(&b[..], &$bytes[..]);
            let mut r = PacketReader::new(&b);
            assert_eq!(<$t as ServerboundPacket>::decode(&mut r).unwrap(), value);
            assert!(r.is_empty());
        };
    }
    #[test]
    fn bundle() {
        rt!(
            BundleItemSelectedC2S,
            BundleItemSelectedC2S {
                slot_id: 300,
                selected_item_index: -1
            },
            [0xac, 2, 0xff, 0xff, 0xff, 0xff, 0x0f]
        );
    }
    #[test]
    fn button() {
        rt!(
            ContainerButtonClickC2S,
            ContainerButtonClickC2S {
                container_id: 300,
                button_id: 129
            },
            [0xac, 2, 0x81, 1]
        );
    }
    #[test]
    fn slot_state() {
        rt!(
            ContainerSlotStateChangedC2S,
            ContainerSlotStateChangedC2S {
                slot_id: 5,
                container_id: 300,
                new_state: true
            },
            [5, 0xac, 2, 1]
        );
    }
    #[test]
    fn place_recipe() {
        rt!(
            PlaceRecipeC2S,
            PlaceRecipeC2S {
                container_id: 128,
                recipe_display_id: 300,
                use_max_items: false
            },
            [0x80, 1, 0xac, 2, 0]
        );
    }
    #[test]
    fn book_settings() {
        rt!(
            RecipeBookChangeSettingsC2S,
            RecipeBookChangeSettingsC2S {
                book_type: RecipeBookType::BlastFurnace,
                is_open: true,
                is_filtering: false
            },
            [2, 1, 0]
        );
    }
    #[test]
    fn seen_recipe() {
        rt!(
            RecipeBookSeenRecipeC2S,
            RecipeBookSeenRecipeC2S {
                recipe_display_id: 16384
            },
            [0x80, 0x80, 1]
        );
    }
    #[test]
    fn rename_utf() {
        rt!(
            RenameItemC2S,
            RenameItemC2S {
                name: "가😀".into()
            },
            [7, 0xea, 0xb0, 0x80, 0xf0, 0x9f, 0x98, 0x80]
        );
    }
    #[test]
    fn select_trade() {
        rt!(
            SelectTradeC2S,
            SelectTradeC2S { selected_slot: 200 },
            [0xc8, 1]
        );
    }
    #[test]
    fn beacon() {
        rt!(
            SetBeaconC2S,
            SetBeaconC2S {
                primary_effect_id: Some(0),
                secondary_effect_id: Some(300)
            },
            [1, 0, 1, 0xac, 2]
        );
        rt!(
            SetBeaconC2S,
            SetBeaconC2S {
                primary_effect_id: None,
                secondary_effect_id: Some(1)
            },
            [0, 1, 1]
        );
        rt!(
            SetBeaconC2S,
            SetBeaconC2S {
                primary_effect_id: None,
                secondary_effect_id: None
            },
            [0, 0]
        );
    }
    #[test]
    fn reject_bad_selection() {
        let mut r = PacketReader::new(&[0, 0xfe, 0xff, 0xff, 0xff, 0x0f]);
        assert!(BundleItemSelectedC2S::decode(&mut r).is_err());
        let mut b = BytesMut::from(&b"old"[..]);
        assert!(
            BundleItemSelectedC2S {
                slot_id: 0,
                selected_item_index: -2
            }
            .encode(&mut b)
            .is_err()
        );
        assert_eq!(&b[..], b"old");
    }
    #[test]
    fn reject_enum_bool() {
        assert!(RecipeBookChangeSettingsC2S::decode(&mut PacketReader::new(&[4, 0, 0])).is_err());
        assert!(ContainerSlotStateChangedC2S::decode(&mut PacketReader::new(&[0, 1, 2])).is_err());
        assert!(SetBeaconC2S::decode(&mut PacketReader::new(&[2, 0])).is_err());
    }
    #[test]
    fn reject_varint_and_trailing() {
        assert!(
            SelectTradeC2S::decode(&mut PacketReader::new(&[0xff, 0xff, 0xff, 0xff, 0x1f]))
                .is_err()
        );
        assert!(SelectTradeC2S::decode(&mut PacketReader::new(&[0x80])).is_err());
        assert!(
            matches!(SelectTradeC2S::decode(&mut PacketReader::new(&[1,2])),
            Err(ProtocolError::TrailingBytes{packet_id,remaining:1}) if packet_id==play::serverbound::SELECT_TRADE)
        );
    }
    #[test]
    fn reject_negative_registry() {
        let neg = [0xff, 0xff, 0xff, 0xff, 0x0f];
        assert!(RecipeBookSeenRecipeC2S::decode(&mut PacketReader::new(&neg)).is_err());
        let mut b = BytesMut::new();
        assert!(
            SetBeaconC2S {
                primary_effect_id: None,
                secondary_effect_id: Some(-1)
            }
            .encode(&mut b)
            .is_err()
        );
        assert!(b.is_empty());
    }
    #[test]
    fn rename_utf16_and_bytes() {
        let p = RenameItemC2S {
            name: "😀".repeat(MAX_UTF16 / 2 + 1),
        };
        let mut b = BytesMut::new();
        assert!(p.encode(&mut b).is_err());
        assert!(b.is_empty());
        let mut prefix = BytesMut::new();
        PacketWriter::new(&mut prefix).write_varint((MAX_UTF8_BYTES + 1) as i32);
        assert!(matches!(
            RenameItemC2S::decode(&mut PacketReader::new(&prefix)),
            Err(ProtocolError::StringTooLong { .. })
        ));
        assert!(RenameItemC2S::decode(&mut PacketReader::new(&[1, 0xff])).is_err());
        assert!(RenameItemC2S::decode(&mut PacketReader::new(&[4, 0xe0])).is_err());
    }
    #[test]
    fn ids_expected() {
        assert_eq!(
            [
                BundleItemSelectedC2S::PACKET_ID,
                ContainerButtonClickC2S::PACKET_ID,
                ContainerSlotStateChangedC2S::PACKET_ID,
                PlaceRecipeC2S::PACKET_ID,
                RecipeBookChangeSettingsC2S::PACKET_ID,
                RecipeBookSeenRecipeC2S::PACKET_ID,
                RenameItemC2S::PACKET_ID,
                SelectTradeC2S::PACKET_ID,
                SetBeaconC2S::PACKET_ID
            ],
            [3, 17, 20, 39, 47, 48, 49, 52, 53]
        );
    }

    #[test]
    fn s11k_play_c2s_inventory_recipe_and_hashed_slot_263_roundtrip() {
        use crate::packets::inventory::HashedStack;
        assert_eq!(
            [
                BundleItemSelectedC2S::PACKET_ID,
                ContainerButtonClickC2S::PACKET_ID,
                ContainerSlotStateChangedC2S::PACKET_ID,
                PlaceRecipeC2S::PACKET_ID,
                RecipeBookChangeSettingsC2S::PACKET_ID,
                RecipeBookSeenRecipeC2S::PACKET_ID,
                RenameItemC2S::PACKET_ID,
                SelectTradeC2S::PACKET_ID,
                SetBeaconC2S::PACKET_ID
            ],
            [3, 17, 20, 39, 47, 48, 49, 52, 53]
        );
        let bundle = BundleItemSelectedC2S {
            slot_id: 300,
            selected_item_index: -1,
        };
        let mut bytes = BytesMut::new();
        bundle.encode(&mut bytes).unwrap();
        assert_eq!(bytes.as_ref(), &[0xac, 2, 0xff, 0xff, 0xff, 0xff, 0x0f]);
        assert_eq!(
            BundleItemSelectedC2S::decode(&mut PacketReader::new(&bytes)).unwrap(),
            bundle
        );
        let slot = ContainerSlotStateChangedC2S {
            slot_id: 1,
            container_id: 300,
            new_state: true,
        };
        bytes.clear();
        slot.encode(&mut bytes).unwrap();
        assert_eq!(bytes.as_ref(), &[1, 0xac, 2, 1]);
        assert_eq!(
            ContainerSlotStateChangedC2S::decode(&mut PacketReader::new(&bytes)).unwrap(),
            slot
        );
        let recipe = PlaceRecipeC2S {
            container_id: 300,
            recipe_display_id: 501,
            use_max_items: false,
        };
        bytes.clear();
        recipe.encode(&mut bytes).unwrap();
        assert_eq!(bytes.as_ref(), &[0xac, 2, 0xf5, 3, 0]);
        assert_eq!(
            PlaceRecipeC2S::decode(&mut PacketReader::new(&bytes)).unwrap(),
            recipe
        );
        // MobEffect holderRegistry: pinned speed=0 and slowness=1, bool
        // presence followed by actual registry IDs (not optional ID+1).
        let beacon = SetBeaconC2S {
            primary_effect_id: Some(0),
            secondary_effect_id: Some(1),
        };
        bytes.clear();
        beacon.encode(&mut bytes).unwrap();
        assert_eq!(bytes.as_ref(), &[1, 0, 1, 1]);
        assert_eq!(
            SetBeaconC2S::decode(&mut PacketReader::new(&bytes)).unwrap(),
            beacon
        );
        let stack = HashedStack::Present {
            item_id: 1,
            count: 2,
            added_hashes: vec![(0, -2)],
            removed: vec![6],
        };
        bytes.clear();
        stack.encode(&mut bytes).unwrap();
        assert_eq!(
            bytes.as_ref(),
            &[1, 1, 2, 1, 0, 0xff, 0xff, 0xff, 0xfe, 1, 6]
        );
        assert_eq!(HashedStack::decode_exact(&bytes).unwrap(), stack);
        assert!(HashedStack::decode_exact(&[1, 1, 2, 1, 122, 0, 0, 0, 0, 0]).is_err());
        assert!(
            BundleItemSelectedC2S::decode(&mut PacketReader::new(&[
                0, 0xfe, 0xff, 0xff, 0xff, 0x0f
            ]))
            .is_err()
        );
    }
}
