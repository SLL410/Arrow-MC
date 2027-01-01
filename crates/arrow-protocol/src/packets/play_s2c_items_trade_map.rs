#![forbid(unsafe_code)]
//! MC 26.3/protocol 777 PLAY S2C wire codecs.
//! Packet fields and recipe/slot dispatch verified against pinned nested
//! JAR and registries report. Stack branches reuse the real inventory
//! ItemStack/ItemStackTemplate codec, presently only 15 added-component
//! payload kinds; exact cost predicates and rich Component remain HOLD.
//! Native inventory/trade authorization and map visibility are separate.
use crate::generated::{
    packet_ids::play,
    registries::{data_component_type, item},
};
use crate::packets::ClientboundPacket;
use crate::packets::inventory::{DataComponent, DataComponentPatch, ItemStack, ItemStackTemplate};
use crate::state::ProtocolState;
use crate::types::{Identifier, PacketReader, PacketWriter, ProtocolError, ProtocolResult};
use bytes::BytesMut;
use std::collections::BTreeSet;
const MAX_BODY: usize = 1024 * 1024;
const MAX_NESTED: usize = 256 * 1024;
const MAX_OFFERS: usize = 256;
const MAX_COST_COMPONENTS: usize = 64;
const MAX_DECORATIONS: usize = 1024;
const MAX_PIXELS: usize = 128 * 128;
const MAP_DECORATION_TYPE_COUNT: i32 = 40;
fn bad(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn cap(n: usize, max: usize) -> ProtocolResult<()> {
    if n > max {
        Err(ProtocolError::LengthExceedsLimit { len: n, max })
    } else {
        Ok(())
    }
}
fn vi(r: &mut PacketReader<'_>) -> ProtocolResult<i32> {
    let mut n = 0u32;
    for i in 0..5 {
        let b = r.read_u8()?;
        if i == 4 && b & 0xf0 != 0 {
            return Err(ProtocolError::VarIntTooLong);
        }
        n |= u32::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            if i > 0 && b == 0 {
                return Err(bad("noncanonical item VarInt", n as i32));
            }
            return Ok(n as i32);
        }
    }
    Err(ProtocolError::VarIntTooLong)
}
fn nn(v: i32, k: &'static str) -> ProtocolResult<i32> {
    if v < 0 { Err(bad(k, v)) } else { Ok(v) }
}
fn positive(v: i32, k: &'static str) -> ProtocolResult<i32> {
    if v < 1 { Err(bad(k, v)) } else { Ok(v) }
}
fn count(r: &mut PacketReader<'_>, m: usize) -> ProtocolResult<usize> {
    let n = vi(r)?;
    let n = usize::try_from(n).map_err(|_| ProtocolError::NegativeLength(n))?;
    cap(n, m)?;
    Ok(n)
}
fn boolean(r: &mut PacketReader<'_>) -> ProtocolResult<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        n => Err(bad("boolean", i32::from(n))),
    }
}
fn end<T: ClientboundPacket>(r: &PacketReader<'_>) -> ProtocolResult<()> {
    if r.is_empty() {
        Ok(())
    } else {
        Err(ProtocolError::TrailingBytes {
            packet_id: T::PACKET_ID,
            remaining: r.remaining(),
        })
    }
}
fn map_decoration_id(v: i32) -> ProtocolResult<i32> {
    if (0..MAP_DECORATION_TYPE_COUNT).contains(&v) {
        Ok(v)
    } else {
        Err(bad("map decoration registry id", v))
    }
}
fn accumulate(total: &mut usize, n: usize) -> ProtocolResult<()> {
    *total = total
        .checked_add(n)
        .ok_or(ProtocolError::LengthExceedsLimit {
            len: usize::MAX,
            max: MAX_BODY,
        })?;
    cap(*total, MAX_BODY)
}
trait Body: Sized {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self>;
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackUse {
    Optional,
    MerchantResult,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackSummary {
    Empty,
    Present { item_id: i32, count: i32 },
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackWire {
    kind: StackUse,
    summary: StackSummary,
    wire: Vec<u8>,
}
impl StackWire {
    pub fn summary(&self) -> StackSummary {
        self.summary
    }
    pub fn empty_optional() -> Self {
        Self {
            kind: StackUse::Optional,
            summary: StackSummary::Empty,
            wire: vec![0],
        }
    }
    // 26.3 ItemStack$1.decode uses count then item holder then patch.
    // ItemStack.STREAM_CODEC wraps Optional with the nonempty check.
    // Reuse real inventory::ItemStack (currently 15 added-component
    // payload types); unknown components fail closed, not skipped.
    pub fn plain_optional(item_id: i32, count: i32) -> ProtocolResult<Self> {
        Self::from_stack(
            StackUse::Optional,
            &ItemStack::Present {
                item_id,
                count,
                patch: DataComponentPatch::default(),
            },
        )
    }
    pub fn from_stack(kind: StackUse, stack: &ItemStack) -> ProtocolResult<Self> {
        let summary = match stack {
            ItemStack::Empty => StackSummary::Empty,
            ItemStack::Present {
                item_id,
                count,
                patch,
            } => {
                if item::by_id(*item_id).is_none() {
                    return Err(bad("unknown item registry id", *item_id));
                }
                positive(*count, "item count")?;
                for &id in &patch.removed {
                    if data_component_type::by_id(id).is_none() {
                        return Err(bad("unknown removed component id", id));
                    }
                }
                StackSummary::Present {
                    item_id: *item_id,
                    count: *count,
                }
            }
        };
        let mut b = BytesMut::new();
        stack.encode(&mut b)?;
        cap(b.len(), MAX_NESTED)?;
        Self::validated(kind, summary, b.to_vec())
    }
    fn read_stack(kind: StackUse, r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let before = r.remaining_slice();
        let mut sub = PacketReader::new(&before[..before.len().min(MAX_NESTED)]);
        let stack = ItemStack::read(&mut sub)?;
        let used = before.len().min(MAX_NESTED) - sub.remaining();
        let value = Self::from_stack(kind, &stack)?;
        // Shared reader admits some permissive forms; canonical re-encode
        // rejects noncanonical booleans/VarInts and cannot consume tails.
        if value.wire.as_slice() != &before[..used] {
            return Err(bad("noncanonical item stack", -1));
        }
        r.read_bytes(used)?;
        Ok(value)
    }
    fn validated(kind: StackUse, summary: StackSummary, wire: Vec<u8>) -> ProtocolResult<Self> {
        match summary {
            StackSummary::Empty if kind == StackUse::MerchantResult => {
                return Err(bad("empty merchant result", 0));
            }
            StackSummary::Empty => return Ok(Self::empty_optional()),
            StackSummary::Present { item_id, count } => {
                nn(item_id, "item registry id")?;
                positive(count, "item count")?;
            }
        }
        Ok(Self {
            kind,
            summary,
            wire,
        })
    }
    fn size(&self) -> usize {
        self.wire.len()
    }
    fn write_kind(&self, w: &mut PacketWriter<'_>, kind: StackUse) -> ProtocolResult<()> {
        if self.kind != kind {
            return Err(bad("wrong ItemStack codec context", 0));
        }
        cap(self.wire.len(), MAX_NESTED)?;
        w.write_slice(&self.wire);
        Ok(())
    }
}
/// id 98: ItemStack.OPTIONAL_STREAM_CODEC only (no presence bool).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetCursorItemS2C {
    pub contents: StackWire,
}
impl Body for SetCursorItemS2C {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            contents: StackWire::read_stack(StackUse::Optional, r)?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        self.contents.write_kind(w, StackUse::Optional)
    }
}
impl ClientboundPacket for SetCursorItemS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_CURSOR_ITEM;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut tmp))?;
        cap(tmp.len(), MAX_BODY)?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl SetCursorItemS2C {
    pub fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        cap(r.remaining(), MAX_BODY)?;
        let p = <Self as Body>::read(r)?;
        end::<Self>(r)?;
        Ok(p)
    }
}

/// id 110: signed VarInt slot followed by the exact same OPTIONAL stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetPlayerInventoryS2C {
    pub slot: i32,
    pub contents: StackWire,
}
impl Body for SetPlayerInventoryS2C {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        Ok(Self {
            slot: vi(r)?,
            contents: StackWire::read_stack(StackUse::Optional, r)?,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(self.slot);
        self.contents.write_kind(w, StackUse::Optional)
    }
}
impl ClientboundPacket for SetPlayerInventoryS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SET_PLAYER_INVENTORY;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut tmp))?;
        cap(tmp.len(), MAX_BODY)?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl SetPlayerInventoryS2C {
    pub fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        cap(r.remaining(), MAX_BODY)?;
        let p = <Self as Body>::read(r)?;
        end::<Self>(r)?;
        Ok(p)
    }
}

// ItemCost: item ID, positive count, DataComponentExactPredicate list of
// TypedDataComponent (component type ID followed by typed payload via
// inventory::DataComponent). Fails closed on unimplemented component IDs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CostComponentWire {
    id: i32,
    payload: Vec<u8>,
}
impl CostComponentWire {
    pub fn id(&self) -> i32 {
        self.id
    }
    pub fn from_component(component: &DataComponent) -> ProtocolResult<Self> {
        let id = known_component(component.id())?;
        let mut payload = BytesMut::new();
        component.write_payload(&mut payload)?;
        cap(payload.len(), MAX_NESTED)?;
        Ok(Self {
            id,
            payload: payload.to_vec(),
        })
    }
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let id = known_component(nn(vi(r)?, "component type id")?)?;
        let before = r.remaining_slice();
        let limit = before.len().min(MAX_NESTED);
        let mut sub = PacketReader::new(&before[..limit]);
        let component = DataComponent::read_payload(id, &mut sub)?;
        let used = limit - sub.remaining();
        let value = Self::from_component(&component)?;
        if value.payload.as_slice() != &before[..used] {
            return Err(bad("noncanonical cost component", -1));
        }
        r.read_bytes(used)?;
        Ok(value)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemCostWire {
    pub item_id: i32,
    pub count: i32,
    pub expected_components: Vec<CostComponentWire>,
}
impl ItemCostWire {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let item_id = nn(vi(r)?, "cost item registry id")?;
        let count_items = positive(vi(r)?, "cost count")?;
        if item::by_id(item_id).is_none() {
            return Err(bad("unknown cost item registry id", item_id));
        }
        let n = count(r, MAX_COST_COMPONENTS)?;
        let mut expected_components = Vec::with_capacity(n);
        let mut ids = BTreeSet::new();
        for _ in 0..n {
            let x = CostComponentWire::read(r)?;
            if !ids.insert(x.id) {
                return Err(bad("duplicate exact component", x.id));
            }
            expected_components.push(x);
        }
        Ok(Self {
            item_id,
            count: count_items,
            expected_components,
        })
    }
    fn budget(&self, total: &mut usize) -> ProtocolResult<()> {
        cap(self.expected_components.len(), MAX_COST_COMPONENTS)?;
        accumulate(total, 15)?;
        let mut seen = BTreeSet::new();
        for x in &self.expected_components {
            if !seen.insert(x.id) {
                return Err(bad("duplicate exact component", x.id));
            }
            cap(x.payload.len(), MAX_NESTED)?;
            accumulate(total, x.payload.len() + 5)?;
        }
        Ok(())
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        if item::by_id(self.item_id).is_none() {
            return Err(bad("unknown cost item registry id", self.item_id));
        }
        w.write_varint(nn(self.item_id, "cost item registry id")?);
        w.write_varint(positive(self.count, "cost count")?);
        w.write_varint(self.expected_components.len() as i32);
        for x in &self.expected_components {
            w.write_varint(known_component(x.id)?);
            w.write_slice(&x.payload);
        }
        Ok(())
    }
}
/// MerchantOffer.writeToStream and createFromStream field order
/// verified; actual result stack must be nonempty.
#[derive(Clone, Debug, PartialEq)]
pub struct MerchantOfferWire {
    pub cost_a: ItemCostWire,
    pub result: StackWire,
    pub cost_b: Option<ItemCostWire>,
    pub out_of_stock: bool,
    pub uses: i32,
    pub max_uses: i32,
    pub xp: i32,
    pub special_price_diff: i32,
    pub price_multiplier: f32,
    pub demand: i32,
}
fn finite(v: f32) -> ProtocolResult<f32> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(bad("nonfinite price multiplier", 0))
    }
}
impl MerchantOfferWire {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let cost_a = ItemCostWire::read(r)?;
        let result = StackWire::read_stack(StackUse::MerchantResult, r)?;
        let cost_b = if boolean(r)? {
            Some(ItemCostWire::read(r)?)
        } else {
            None
        };
        Ok(Self {
            cost_a,
            result,
            cost_b,
            out_of_stock: boolean(r)?,
            uses: r.read_i32()?,
            max_uses: r.read_i32()?,
            xp: r.read_i32()?,
            special_price_diff: r.read_i32()?,
            price_multiplier: finite(r.read_f32()?)?,
            demand: r.read_i32()?,
        })
    }
    fn budget(&self, total: &mut usize) -> ProtocolResult<()> {
        self.cost_a.budget(total)?;
        accumulate(total, self.result.size() + 26)?;
        if let Some(c) = &self.cost_b {
            c.budget(total)?;
        }
        Ok(())
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        self.cost_a.write(w)?;
        self.result.write_kind(w, StackUse::MerchantResult)?;
        w.write_bool(self.cost_b.is_some());
        if let Some(c) = &self.cost_b {
            c.write(w)?;
        }
        w.write_bool(self.out_of_stock);
        w.write_i32(self.uses);
        w.write_i32(self.max_uses);
        w.write_i32(self.xp);
        w.write_i32(self.special_price_diff);
        w.write_f32(finite(self.price_multiplier)?);
        w.write_i32(self.demand);
        Ok(())
    }
}
/// id 53: CONTAINER_ID, MerchantOffers, villagerLevel VarInt, villagerXp
/// VarInt, showProgress bool, canRestock bool. No trade/charge action.
#[derive(Clone, Debug, PartialEq)]
pub struct MerchantOffersS2C {
    pub container_id: i32,
    pub offers: Vec<MerchantOfferWire>,
    pub villager_level: i32,
    pub villager_xp: i32,
    pub show_progress: bool,
    pub can_restock: bool,
}
impl MerchantOffersS2C {
    fn suffix(
        r: &mut PacketReader<'_>,
        container_id: i32,
        offers: Vec<MerchantOfferWire>,
    ) -> ProtocolResult<Self> {
        Ok(Self {
            container_id,
            offers,
            villager_level: vi(r)?,
            villager_xp: vi(r)?,
            show_progress: boolean(r)?,
            can_restock: boolean(r)?,
        })
    }
}
impl Body for MerchantOffersS2C {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let container_id = vi(r)?;
        let n = count(r, MAX_OFFERS)?;
        let mut offers = Vec::with_capacity(n);
        for _ in 0..n {
            offers.push(MerchantOfferWire::read(r)?);
        }
        Self::suffix(r, container_id, offers)
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        cap(self.offers.len(), MAX_OFFERS)?;
        let mut total = 22;
        for x in &self.offers {
            x.budget(&mut total)?;
        }
        w.write_varint(self.container_id);
        w.write_varint(self.offers.len() as i32);
        for x in &self.offers {
            x.write(w)?;
        }
        w.write_varint(self.villager_level);
        w.write_varint(self.villager_xp);
        w.write_bool(self.show_progress);
        w.write_bool(self.can_restock);
        Ok(())
    }
}
impl ClientboundPacket for MerchantOffersS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::MERCHANT_OFFERS;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut tmp))?;
        cap(tmp.len(), MAX_BODY)?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl MerchantOffersS2C {
    pub fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        cap(r.remaining(), MAX_BODY)?;
        let p = <Self as Body>::read(r)?;
        end::<Self>(r)?;
        Ok(p)
    }
}

// Reference: pinned registries.json RecipeDisplay IDs 0..4 and SlotDisplay
// IDs 0..10; javap <clinit> plus getter BootstrapMethods in each subtype.
// ItemStackTemplate delegates to the real shared inventory decoder (15
// added component types at this base). Rich inline trim descriptions still
// require a complete Component codec; a literal TAG_String is supported.
const SLOT_DEPTH: usize = 32;
const SLOT_NODES: usize = 65_536;
const SLOT_LIST: usize = 4096;

pub(crate) struct RecipeWireBudget(usize);
impl RecipeWireBudget {
    pub(crate) fn new() -> Self {
        Self(SLOT_NODES)
    }
    fn visit(&mut self, depth: usize) -> ProtocolResult<()> {
        cap(depth, SLOT_DEPTH)?;
        self.0 = self
            .0
            .checked_sub(1)
            .ok_or_else(|| bad("recipe display node budget", -1))?;
        Ok(())
    }
    fn list(&mut self, n: usize) -> ProtocolResult<()> {
        self.0 = self
            .0
            .checked_sub(n)
            .ok_or_else(|| bad("recipe member budget", -1))?;
        Ok(())
    }
}
fn known_item(id: i32) -> ProtocolResult<i32> {
    if item::by_id(id).is_none() {
        Err(bad("unknown item registry id", id))
    } else {
        Ok(id)
    }
}
fn known_component(id: i32) -> ProtocolResult<i32> {
    if data_component_type::by_id(id).is_none() {
        Err(bad("unknown component registry id", id))
    } else {
        Ok(id)
    }
}
fn recipe_identifier(r: &mut PacketReader<'_>) -> ProtocolResult<Identifier> {
    let n = count(r, 32767 * 3)?;
    let s = std::str::from_utf8(r.read_bytes(n)?)?;
    cap(s.encode_utf16().count(), 32767)?;
    Identifier::parse(s)
}
fn put_recipe_identifier(w: &mut PacketWriter<'_>, id: &Identifier) -> ProtocolResult<()> {
    let s = id.as_str();
    cap(s.encode_utf16().count(), 32767)?;
    w.write_varint(s.len() as i32);
    w.write_slice(s.as_bytes());
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemHolderSetWire {
    Tag(Identifier),
    Direct(Vec<i32>),
}
impl ItemHolderSetWire {
    // ByteBufCodecs$34 writes 0 then tag Identifier or n+1 then n raw
    // item holderRegistry IDs. Named tags bind in the recipient's registry.
    pub(crate) fn read(r: &mut PacketReader<'_>, b: &mut RecipeWireBudget) -> ProtocolResult<Self> {
        let raw = nn(vi(r)?, "holder set selector")?;
        if raw == 0 {
            return Ok(Self::Tag(recipe_identifier(r)?));
        }
        let n = (raw - 1) as usize;
        cap(n, SLOT_LIST)?;
        cap(n, r.remaining())?;
        b.list(n)?;
        let mut ids = Vec::with_capacity(n);
        for _ in 0..n {
            ids.push(known_item(vi(r)?)?);
        }
        Ok(Self::Direct(ids))
    }
    pub(crate) fn put(
        &self,
        w: &mut PacketWriter<'_>,
        b: &mut RecipeWireBudget,
    ) -> ProtocolResult<()> {
        match self {
            Self::Tag(id) => {
                w.write_varint(0);
                put_recipe_identifier(w, id)?;
            }
            Self::Direct(ids) => {
                cap(ids.len(), SLOT_LIST)?;
                b.list(ids.len())?;
                w.write_varint(ids.len() as i32 + 1);
                for &id in ids {
                    w.write_varint(known_item(id)?);
                }
            }
        }
        Ok(())
    }
    pub(crate) fn ingredient(&self) -> ProtocolResult<()> {
        // Ingredient constructor rejects empty direct lists and AIR.
        match self {
            Self::Direct(ids)
                if ids.is_empty()
                    || ids.iter().any(|&i| item::by_id(i) == Some("minecraft:air")) =>
            {
                Err(bad("empty/air ingredient", -1))
            }
            Self::Direct(_) | Self::Tag(_) => Ok(()),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrimPatternWire {
    Reference(i32),
    Direct {
        asset_id: Identifier,
        description: MapNameWire,
        decal: bool,
    },
}
#[derive(Clone, Debug, PartialEq)]
pub enum SlotDisplayWire {
    Empty,
    AnyFuel,
    WithAnyPotion(Box<Self>),
    OnlyWithComponent {
        source: Box<Self>,
        component_id: i32,
    },
    Item(i32),
    ItemStack(ItemStackTemplate),
    Tag(ItemHolderSetWire),
    Dyed {
        dye: Box<Self>,
        target: Box<Self>,
    },
    SmithingTrim {
        base: Box<Self>,
        material: Box<Self>,
        pattern: TrimPatternWire,
    },
    WithRemainder {
        input: Box<Self>,
        remainder: Box<Self>,
    },
    Composite(Vec<Self>),
}
impl SlotDisplayWire {
    fn list_read(
        r: &mut PacketReader<'_>,
        b: &mut RecipeWireBudget,
        depth: usize,
    ) -> ProtocolResult<Vec<Self>> {
        let n = count(r, SLOT_LIST)?;
        cap(n, r.remaining())?;
        let mut out = Vec::with_capacity(n.min(256));
        for _ in 0..n {
            out.push(Self::read(r, b, depth)?);
        }
        Ok(out)
    }
    fn list_put(
        values: &[Self],
        w: &mut PacketWriter<'_>,
        b: &mut RecipeWireBudget,
        depth: usize,
    ) -> ProtocolResult<()> {
        cap(values.len(), SLOT_LIST)?;
        w.write_varint(values.len() as i32);
        for v in values {
            v.put(w, b, depth)?;
        }
        Ok(())
    }
    fn checked_template(v: &ItemStackTemplate) -> ProtocolResult<BytesMut> {
        known_item(v.item_id)?;
        positive(v.count, "display stack count")?;
        for &id in &v.patch.removed {
            known_component(id)?;
        }
        let mut bytes = BytesMut::new();
        v.write(&mut bytes)?;
        cap(bytes.len(), MAX_NESTED)?;
        Ok(bytes)
    }
    pub(crate) fn read(
        r: &mut PacketReader<'_>,
        b: &mut RecipeWireBudget,
        depth: usize,
    ) -> ProtocolResult<Self> {
        b.visit(depth)?;
        Ok(match vi(r)? {
            0 => Self::Empty,
            1 => Self::AnyFuel,
            2 => Self::WithAnyPotion(Box::new(Self::read(r, b, depth + 1)?)),
            3 => Self::OnlyWithComponent {
                source: Box::new(Self::read(r, b, depth + 1)?),
                component_id: known_component(vi(r)?)?,
            },
            4 => Self::Item(known_item(vi(r)?)?),
            5 => {
                let before = r.remaining_slice();
                let mut sub = PacketReader::new(&before[..before.len().min(MAX_NESTED)]);
                let value = ItemStackTemplate::read(&mut sub)?;
                let n = before.len().min(MAX_NESTED) - sub.remaining();
                if Self::checked_template(&value)?.as_ref() != &before[..n] {
                    return Err(bad("noncanonical item stack template", -1));
                }
                r.read_bytes(n)?;
                Self::ItemStack(value)
            }
            6 => Self::Tag(ItemHolderSetWire::read(r, b)?),
            7 => Self::Dyed {
                dye: Box::new(Self::read(r, b, depth + 1)?),
                target: Box::new(Self::read(r, b, depth + 1)?),
            },
            8 => {
                let base = Box::new(Self::read(r, b, depth + 1)?);
                let material = Box::new(Self::read(r, b, depth + 1)?);
                let selector = nn(vi(r)?, "trim holder selector")?;
                let pattern = if selector == 0 {
                    TrimPatternWire::Direct {
                        asset_id: recipe_identifier(r)?,
                        description: MapNameWire::read_literal(r)?,
                        decal: boolean(r)?,
                    }
                } else {
                    TrimPatternWire::Reference(selector - 1)
                };
                Self::SmithingTrim {
                    base,
                    material,
                    pattern,
                }
            }
            9 => Self::WithRemainder {
                input: Box::new(Self::read(r, b, depth + 1)?),
                remainder: Box::new(Self::read(r, b, depth + 1)?),
            },
            10 => Self::Composite(Self::list_read(r, b, depth + 1)?),
            id => return Err(bad("SlotDisplay type", id)),
        })
    }
    pub(crate) fn put(
        &self,
        w: &mut PacketWriter<'_>,
        b: &mut RecipeWireBudget,
        depth: usize,
    ) -> ProtocolResult<()> {
        b.visit(depth)?;
        match self {
            Self::Empty => w.write_varint(0),
            Self::AnyFuel => w.write_varint(1),
            Self::WithAnyPotion(v) => {
                w.write_varint(2);
                v.put(w, b, depth + 1)?;
            }
            Self::OnlyWithComponent {
                source,
                component_id,
            } => {
                w.write_varint(3);
                source.put(w, b, depth + 1)?;
                w.write_varint(known_component(*component_id)?);
            }
            Self::Item(id) => {
                w.write_varint(4);
                w.write_varint(known_item(*id)?);
            }
            Self::ItemStack(v) => {
                w.write_varint(5);
                w.write_slice(&Self::checked_template(v)?);
            }
            Self::Tag(set) => {
                w.write_varint(6);
                set.put(w, b)?;
            }
            Self::Dyed { dye, target } => {
                w.write_varint(7);
                dye.put(w, b, depth + 1)?;
                target.put(w, b, depth + 1)?;
            }
            Self::SmithingTrim {
                base,
                material,
                pattern,
            } => {
                w.write_varint(8);
                base.put(w, b, depth + 1)?;
                material.put(w, b, depth + 1)?;
                match pattern {
                    TrimPatternWire::Reference(id) => {
                        w.write_varint(
                            nn(*id, "trim holder id")?
                                .checked_add(1)
                                .ok_or_else(|| bad("trim holder overflow", *id))?,
                        );
                    }
                    TrimPatternWire::Direct {
                        asset_id,
                        description,
                        decal,
                    } => {
                        w.write_varint(0);
                        put_recipe_identifier(w, asset_id)?;
                        description.put_literal(w)?;
                        w.write_bool(*decal);
                    }
                }
            }
            Self::WithRemainder { input, remainder } => {
                w.write_varint(9);
                input.put(w, b, depth + 1)?;
                remainder.put(w, b, depth + 1)?;
            }
            Self::Composite(values) => {
                w.write_varint(10);
                Self::list_put(values, w, b, depth + 1)?;
            }
        }
        cap(w.inner_mut().len(), MAX_BODY)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum RecipeDisplayWire {
    Shapeless {
        ingredients: Vec<SlotDisplayWire>,
        result: SlotDisplayWire,
        station: SlotDisplayWire,
    },
    Shaped {
        width: i32,
        height: i32,
        ingredients: Vec<SlotDisplayWire>,
        result: SlotDisplayWire,
        station: SlotDisplayWire,
    },
    Furnace {
        ingredient: SlotDisplayWire,
        fuel: SlotDisplayWire,
        result: SlotDisplayWire,
        station: SlotDisplayWire,
        duration: i32,
        experience: f32,
    },
    Stonecutter {
        input: SlotDisplayWire,
        result: SlotDisplayWire,
        station: SlotDisplayWire,
    },
    Smithing {
        template: SlotDisplayWire,
        base: SlotDisplayWire,
        addition: SlotDisplayWire,
        result: SlotDisplayWire,
        station: SlotDisplayWire,
    },
}
impl RecipeDisplayWire {
    fn dimensions(width: i32, height: i32, n: usize) -> ProtocolResult<()> {
        positive(width, "recipe width")?;
        positive(height, "recipe height")?;
        let area = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| bad("recipe area", -1))?;
        cap(area, SLOT_LIST)?;
        if area != n {
            return Err(bad("recipe width*height mismatch", -1));
        }
        Ok(())
    }
    pub(crate) fn read(r: &mut PacketReader<'_>, b: &mut RecipeWireBudget) -> ProtocolResult<Self> {
        b.visit(0)?;
        Ok(match vi(r)? {
            0 => Self::Shapeless {
                ingredients: SlotDisplayWire::list_read(r, b, 1)?,
                result: SlotDisplayWire::read(r, b, 1)?,
                station: SlotDisplayWire::read(r, b, 1)?,
            },
            1 => {
                let width = positive(vi(r)?, "recipe width")?;
                let height = positive(vi(r)?, "recipe height")?;
                let ingredients = SlotDisplayWire::list_read(r, b, 1)?;
                Self::dimensions(width, height, ingredients.len())?;
                Self::Shaped {
                    width,
                    height,
                    ingredients,
                    result: SlotDisplayWire::read(r, b, 1)?,
                    station: SlotDisplayWire::read(r, b, 1)?,
                }
            }
            2 => Self::Furnace {
                ingredient: SlotDisplayWire::read(r, b, 1)?,
                fuel: SlotDisplayWire::read(r, b, 1)?,
                result: SlotDisplayWire::read(r, b, 1)?,
                station: SlotDisplayWire::read(r, b, 1)?,
                duration: nn(vi(r)?, "furnace duration")?,
                experience: finite(r.read_f32()?)?,
            },
            3 => Self::Stonecutter {
                input: SlotDisplayWire::read(r, b, 1)?,
                result: SlotDisplayWire::read(r, b, 1)?,
                station: SlotDisplayWire::read(r, b, 1)?,
            },
            4 => Self::Smithing {
                template: SlotDisplayWire::read(r, b, 1)?,
                base: SlotDisplayWire::read(r, b, 1)?,
                addition: SlotDisplayWire::read(r, b, 1)?,
                result: SlotDisplayWire::read(r, b, 1)?,
                station: SlotDisplayWire::read(r, b, 1)?,
            },
            id => return Err(bad("RecipeDisplay type", id)),
        })
    }
    pub(crate) fn put(
        &self,
        w: &mut PacketWriter<'_>,
        b: &mut RecipeWireBudget,
    ) -> ProtocolResult<()> {
        b.visit(0)?;
        match self {
            Self::Shapeless {
                ingredients,
                result,
                station,
            } => {
                w.write_varint(0);
                SlotDisplayWire::list_put(ingredients, w, b, 1)?;
                result.put(w, b, 1)?;
                station.put(w, b, 1)?;
            }
            Self::Shaped {
                width,
                height,
                ingredients,
                result,
                station,
            } => {
                Self::dimensions(*width, *height, ingredients.len())?;
                w.write_varint(1);
                w.write_varint(*width);
                w.write_varint(*height);
                SlotDisplayWire::list_put(ingredients, w, b, 1)?;
                result.put(w, b, 1)?;
                station.put(w, b, 1)?;
            }
            Self::Furnace {
                ingredient,
                fuel,
                result,
                station,
                duration,
                experience,
            } => {
                w.write_varint(2);
                ingredient.put(w, b, 1)?;
                fuel.put(w, b, 1)?;
                result.put(w, b, 1)?;
                station.put(w, b, 1)?;
                w.write_varint(nn(*duration, "furnace duration")?);
                w.write_f32(finite(*experience)?);
            }
            Self::Stonecutter {
                input,
                result,
                station,
            } => {
                w.write_varint(3);
                input.put(w, b, 1)?;
                result.put(w, b, 1)?;
                station.put(w, b, 1)?;
            }
            Self::Smithing {
                template,
                base,
                addition,
                result,
                station,
            } => {
                w.write_varint(4);
                template.put(w, b, 1)?;
                base.put(w, b, 1)?;
                addition.put(w, b, 1)?;
                result.put(w, b, 1)?;
                station.put(w, b, 1)?;
            }
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct PlaceGhostRecipeS2C {
    pub container_id: i32,
    pub display: RecipeDisplayWire,
}
impl Body for PlaceGhostRecipeS2C {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let container_id = vi(r)?;
        let display = RecipeDisplayWire::read(r, &mut RecipeWireBudget::new())?;
        Ok(Self {
            container_id,
            display,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(self.container_id);
        self.display.put(w, &mut RecipeWireBudget::new())
    }
}
impl ClientboundPacket for PlaceGhostRecipeS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::PLACE_GHOST_RECIPE;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut tmp))?;
        cap(tmp.len(), MAX_BODY)?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl PlaceGhostRecipeS2C {
    pub fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        cap(r.remaining(), MAX_BODY)?;
        let p = <Self as Body>::read(r)?;
        end::<Self>(r)?;
        Ok(p)
    }
}

// Shared typed text Component codec used by all concrete packet fields
// in these modules. The legacy MapNameWire/read_literal names are kept for
// callers; semantic text, translation arguments, keybind, mixed sequences
// and basic noninteractive styles are now accepted. Other registry-bearing
// content/style variants still fail closed, not arbitrary NBT passthrough.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapNameWire {
    wire: Vec<u8>,
}
impl MapNameWire {
    pub fn literal(s: &str) -> ProtocolResult<Self> {
        let value = super::play_s2c_combat_effects::TrustedComponentWire::literal(s)?;
        Ok(Self {
            wire: value.as_bytes().to_vec(),
        })
    }
    pub fn from_text_bytes(bytes: &[u8]) -> ProtocolResult<Self> {
        let value = super::play_s2c_combat_effects::TrustedComponentWire::from_text_bytes(bytes)?;
        Ok(Self {
            wire: value.as_bytes().to_vec(),
        })
    }
    pub(crate) fn read_literal(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let value = super::play_s2c_combat_effects::TrustedComponentWire::read_embedded(r)?;
        Ok(Self {
            wire: value.as_bytes().to_vec(),
        })
    }
    pub(crate) fn put_literal(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        super::play_s2c_combat_effects::TrustedComponentWire::from_text_bytes(&self.wire)?;
        w.write_slice(&self.wire);
        Ok(())
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.wire
    }
}
/// MapDecoration: icon registry id (`minecraft:map_decoration_type` 0..40),
/// signed x/z/rotation and optional literal network-NBT Component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapDecorationWire {
    pub icon_type: i32,
    pub x: i8,
    pub z: i8,
    pub rot: i8,
    pub name: Option<MapNameWire>,
}
impl MapDecorationWire {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let icon_type = map_decoration_id(vi(r)?)?;
        let x = r.read_i8()?;
        let z = r.read_i8()?;
        let rot = r.read_i8()?;
        let name = if boolean(r)? {
            Some(MapNameWire::read_literal(r)?)
        } else {
            None
        };
        Ok(Self {
            icon_type,
            x,
            z,
            rot,
            name,
        })
    }
    fn budget(&self, total: &mut usize) -> ProtocolResult<()> {
        accumulate(total, 9)?;
        if let Some(n) = &self.name {
            cap(n.wire.len(), MAX_NESTED)?;
            accumulate(total, n.wire.len())?;
        }
        Ok(())
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        w.write_varint(map_decoration_id(self.icon_type)?);
        w.write_i8(self.x);
        w.write_i8(self.z);
        w.write_i8(self.rot);
        w.write_bool(self.name.is_some());
        if let Some(n) = &self.name {
            n.put_literal(w)?;
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapPatchWire {
    pub columns: u8,
    pub rows: u8,
    pub start_x: u8,
    pub start_y: u8,
    pub data: Vec<u8>,
}
impl MapPatchWire {
    fn area(x: u8, y: u8, cols: u8, rows: u8) -> ProtocolResult<usize> {
        let (x, y, w, h) = (
            usize::from(x),
            usize::from(y),
            usize::from(cols),
            usize::from(rows),
        );
        if w == 0 || h == 0 || x + w > 128 || y + h > 128 {
            return Err(bad("map patch rectangle", 0));
        }
        Ok(w * h)
    }
    fn validate(&self) -> ProtocolResult<usize> {
        let n = Self::area(self.start_x, self.start_y, self.columns, self.rows)?;
        if n != self.data.len() {
            return Err(bad(
                "map patch data length",
                self.data.len().min(i32::MAX as usize) as i32,
            ));
        }
        Ok(n)
    }
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Option<Self>> {
        let columns = r.read_u8()?;
        if columns == 0 {
            return Ok(None);
        }
        let rows = r.read_u8()?;
        let start_x = r.read_u8()?;
        let start_y = r.read_u8()?;
        let want = Self::area(start_x, start_y, columns, rows)?;
        let n = count(r, MAX_PIXELS)?;
        if n != want {
            return Err(bad("map patch data length", n as i32));
        }
        Ok(Some(Self {
            columns,
            rows,
            start_x,
            start_y,
            data: r.read_bytes(n)?.to_vec(),
        }))
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        let n = self.validate()?;
        w.write_u8(self.columns);
        w.write_u8(self.rows);
        w.write_u8(self.start_x);
        w.write_u8(self.start_y);
        w.write_varint(n as i32);
        w.write_slice(&self.data);
        Ok(())
    }
}
/// id 52. Pinned MapItemData/MapDecoration/MapPatch codecs use MapId
/// VarInt, scale, locked, optional list, then zero-width patch sentinel.
/// Rich map name Component codec remains an explicit dependency.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapItemDataS2C {
    pub map_id: i32,
    pub scale: i8,
    pub locked: bool,
    pub decorations: Option<Vec<MapDecorationWire>>,
    pub color_patch: Option<MapPatchWire>,
}
impl Body for MapItemDataS2C {
    fn read(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let map_id = vi(r)?;
        let scale = r.read_i8()?;
        let locked = boolean(r)?;
        let decorations = if boolean(r)? {
            let n = count(r, MAX_DECORATIONS)?;
            let mut d = Vec::with_capacity(n);
            for _ in 0..n {
                d.push(MapDecorationWire::read(r)?);
            }
            Some(d)
        } else {
            None
        };
        let color_patch = MapPatchWire::read(r)?;
        Ok(Self {
            map_id,
            scale,
            locked,
            decorations,
            color_patch,
        })
    }
    fn write(&self, w: &mut PacketWriter<'_>) -> ProtocolResult<()> {
        let mut total = 20;
        if let Some(d) = &self.decorations {
            cap(d.len(), MAX_DECORATIONS)?;
            for e in d {
                e.budget(&mut total)?;
            }
        }
        if let Some(p) = &self.color_patch {
            accumulate(&mut total, p.validate()? + 9)?;
        }
        w.write_varint(self.map_id);
        w.write_i8(self.scale);
        w.write_bool(self.locked);
        w.write_bool(self.decorations.is_some());
        if let Some(d) = &self.decorations {
            w.write_varint(d.len() as i32);
            for e in d {
                e.write(w)?;
            }
        }
        if let Some(p) = &self.color_patch {
            p.write(w)?;
        } else {
            w.write_u8(0);
        }
        Ok(())
    }
}
impl ClientboundPacket for MapItemDataS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::MAP_ITEM_DATA;
    fn encode(&self, b: &mut BytesMut) -> ProtocolResult<()> {
        let mut tmp = BytesMut::new();
        <Self as Body>::write(self, &mut PacketWriter::new(&mut tmp))?;
        cap(tmp.len(), MAX_BODY)?;
        b.extend_from_slice(&tmp);
        Ok(())
    }
}
impl MapItemDataS2C {
    pub fn decode(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        cap(r.remaining(), MAX_BODY)?;
        let p = <Self as Body>::read(r)?;
        end::<Self>(r)?;
        Ok(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    macro_rules! rt {
        ($t:ty,$val:expr,$expected:expr) => {
            let value: $t = $val;
            let mut b = BytesMut::new();
            value.encode(&mut b).unwrap();
            assert_eq!(&b[..], &$expected[..]);
            assert_eq!(<$t>::decode(&mut PacketReader::new(&b)).unwrap(), value);
        };
    }
    #[test]
    fn cursor_empty() {
        rt!(
            SetCursorItemS2C,
            SetCursorItemS2C {
                contents: StackWire::empty_optional()
            },
            [0]
        );
    }
    #[test]
    fn player_inventory_plain() {
        rt!(
            SetPlayerInventoryS2C,
            SetPlayerInventoryS2C {
                slot: 300,
                contents: StackWire::plain_optional(7, 2).unwrap()
            },
            [0xac, 2, 2, 7, 0, 0]
        );
    }
    #[test]
    fn merchant_empty() {
        rt!(
            MerchantOffersS2C,
            MerchantOffersS2C {
                container_id: 300,
                offers: vec![],
                villager_level: 2,
                villager_xp: 5,
                show_progress: true,
                can_restock: false
            },
            [0xac, 2, 0, 2, 5, 1, 0]
        );
    }
    #[test]
    fn cursor_real_component_and_merchant_exact_cost_components() {
        use crate::packets::inventory::{DataComponent, component_ids};
        let stack = ItemStack::Present {
            item_id: 7,
            count: 1,
            patch: DataComponentPatch {
                added: vec![DataComponent::MaxStackSize(16)],
                removed: vec![],
            },
        };
        let cursor = SetCursorItemS2C {
            contents: StackWire::from_stack(StackUse::Optional, &stack).unwrap(),
        };
        let mut b = BytesMut::new();
        cursor.encode(&mut b).unwrap();
        let mut expected = BytesMut::from(&[1, 7, 1, 0][..]);
        let mut w = PacketWriter::new(&mut expected);
        w.write_varint(component_ids::MAX_STACK_SIZE);
        w.write_varint(16);
        assert_eq!(b, expected);
        assert_eq!(
            SetCursorItemS2C::decode(&mut PacketReader::new(&b)).unwrap(),
            cursor
        );
        for cut in 0..b.len() {
            assert!(SetCursorItemS2C::decode(&mut PacketReader::new(&b[..cut])).is_err());
        }
        let max_stack_cost =
            CostComponentWire::from_component(&DataComponent::MaxStackSize(16)).unwrap();
        let unbreakable_cost =
            CostComponentWire::from_component(&DataComponent::Unbreakable).unwrap();
        assert_eq!(max_stack_cost.id(), component_ids::MAX_STACK_SIZE);
        assert_eq!(unbreakable_cost.id(), component_ids::UNBREAKABLE);
        let p = MerchantOffersS2C {
            container_id: 1,
            offers: vec![MerchantOfferWire {
                cost_a: ItemCostWire {
                    item_id: 3,
                    count: 2,
                    expected_components: vec![max_stack_cost, unbreakable_cost],
                },
                result: StackWire::from_stack(StackUse::MerchantResult, &stack).unwrap(),
                cost_b: Some(ItemCostWire {
                    item_id: 1,
                    count: 1,
                    expected_components: vec![],
                }),
                out_of_stock: false,
                uses: 0,
                max_uses: 5,
                xp: 2,
                special_price_diff: -1,
                price_multiplier: 0.5,
                demand: 3,
            }],
            villager_level: 2,
            villager_xp: 3,
            show_progress: true,
            can_restock: false,
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(&b[..5], &[1, 1, 3, 2, 2]);
        assert_eq!(
            MerchantOffersS2C::decode(&mut PacketReader::new(&b)).unwrap(),
            p
        );
        for cut in 0..b.len() {
            assert!(MerchantOffersS2C::decode(&mut PacketReader::new(&b[..cut])).is_err());
        }
        let mut extra = b.clone();
        extra.extend_from_slice(&[0]);
        assert!(MerchantOffersS2C::decode(&mut PacketReader::new(&extra)).is_err());
        assert!(StackWire::from_stack(StackUse::MerchantResult, &ItemStack::Empty).is_err());
        // Fail closed on out-of-range DataComponent ID (122 > 0..=121) in ItemCost exact predicate.
        let bad_cost = [
            1, 1, 3, 2, 1, 122, 0, 1, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0,
            0, 0x3f, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0,
        ];
        assert!(MerchantOffersS2C::decode(&mut PacketReader::new(&bad_cost)).is_err());
    }
    #[test]
    fn ghost_real_furnace_display() {
        let p = PlaceGhostRecipeS2C {
            container_id: 300,
            display: RecipeDisplayWire::Furnace {
                ingredient: SlotDisplayWire::Empty,
                fuel: SlotDisplayWire::AnyFuel,
                result: SlotDisplayWire::Item(7),
                station: SlotDisplayWire::Empty,
                duration: 200,
                experience: 0.5,
            },
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(&b[..], &[0xac, 2, 2, 0, 1, 4, 7, 0, 0xc8, 1, 0x3f, 0, 0, 0]);
        assert_eq!(
            PlaceGhostRecipeS2C::decode(&mut PacketReader::new(&b)).unwrap(),
            p
        );
        for cut in 0..b.len() {
            assert!(PlaceGhostRecipeS2C::decode(&mut PacketReader::new(&b[..cut])).is_err());
        }
        let mut extra = b.clone();
        extra.extend_from_slice(&[0]);
        assert!(PlaceGhostRecipeS2C::decode(&mut PacketReader::new(&extra)).is_err());
        assert!(PlaceGhostRecipeS2C::decode(&mut PacketReader::new(&[1, 5])).is_err());
        assert!(PlaceGhostRecipeS2C::decode(&mut PacketReader::new(&[1, 3, 11, 0, 0])).is_err());
    }
    #[test]
    fn recipe_display_other_variants() {
        use SlotDisplayWire as S;
        let e = S::Empty;
        for display in [
            RecipeDisplayWire::Shapeless {
                ingredients: vec![S::Tag(ItemHolderSetWire::Direct(vec![1, 7]))],
                result: S::Item(7),
                station: e.clone(),
            },
            RecipeDisplayWire::Shaped {
                width: 1,
                height: 1,
                ingredients: vec![S::WithRemainder {
                    input: Box::new(S::Item(1)),
                    remainder: Box::new(S::Item(7)),
                }],
                result: e.clone(),
                station: e.clone(),
            },
            RecipeDisplayWire::Stonecutter {
                input: S::Composite(vec![
                    S::AnyFuel,
                    S::OnlyWithComponent {
                        source: Box::new(S::Item(1)),
                        component_id: crate::packets::inventory::component_ids::MAX_STACK_SIZE,
                    },
                ]),
                result: e.clone(),
                station: e.clone(),
            },
            RecipeDisplayWire::Smithing {
                template: S::WithAnyPotion(Box::new(S::Item(7))),
                base: S::Dyed {
                    dye: Box::new(S::Item(1)),
                    target: Box::new(S::Item(7)),
                },
                addition: S::SmithingTrim {
                    base: Box::new(S::Item(7)),
                    material: Box::new(S::Item(1)),
                    pattern: TrimPatternWire::Reference(0),
                },
                result: S::ItemStack(ItemStackTemplate {
                    item_id: 7,
                    count: 1,
                    patch: DataComponentPatch::default(),
                }),
                station: e,
            },
        ] {
            let p = PlaceGhostRecipeS2C {
                container_id: 1,
                display,
            };
            let mut b = BytesMut::new();
            p.encode(&mut b).unwrap();
            assert_eq!(
                PlaceGhostRecipeS2C::decode(&mut PacketReader::new(&b)).unwrap(),
                p
            );
        }
    }
    #[test]
    fn map_absent() {
        rt!(
            MapItemDataS2C,
            MapItemDataS2C {
                map_id: 4,
                scale: 1,
                locked: false,
                decorations: None,
                color_patch: None
            },
            [4, 1, 0, 0, 0]
        );
    }
    #[test]
    fn map_empty_decorations() {
        rt!(
            MapItemDataS2C,
            MapItemDataS2C {
                map_id: 4,
                scale: 1,
                locked: false,
                decorations: Some(vec![]),
                color_patch: None
            },
            [4, 1, 0, 1, 0, 0]
        );
    }
    #[test]
    fn map_patch_and_name() {
        let p = MapItemDataS2C {
            map_id: 300,
            scale: 2,
            locked: true,
            decorations: Some(vec![MapDecorationWire {
                icon_type: 1,
                x: -1,
                z: 2,
                rot: 3,
                name: Some(MapNameWire::literal("A\0").unwrap()),
            }]),
            color_patch: Some(MapPatchWire {
                columns: 2,
                rows: 1,
                start_x: 126,
                start_y: 127,
                data: vec![8, 9],
            }),
        };
        rt!(
            MapItemDataS2C,
            p,
            [
                0xac, 2, 2, 1, 1, 1, 1, 0xff, 2, 3, 1, 8, 0, 3, b'A', 0xc0, 0x80, 2, 1, 126, 127,
                2, 8, 9
            ]
        );
    }
    #[test]
    fn map_full_width() {
        let p = MapItemDataS2C {
            map_id: 1,
            scale: 0,
            locked: false,
            decorations: None,
            color_patch: Some(MapPatchWire {
                columns: 128,
                rows: 128,
                start_x: 0,
                start_y: 0,
                data: vec![7; MAX_PIXELS],
            }),
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(&b[..8], &[1, 0, 0, 0, 128, 128, 0, 0]);
        assert_eq!(
            MapItemDataS2C::decode(&mut PacketReader::new(&b)).unwrap(),
            p
        );
    }
    #[test]
    fn reject_map_bounds() {
        assert!(
            MapItemDataS2C::decode(&mut PacketReader::new(&[1, 0, 0, 0, 2, 1, 127, 0, 2, 1, 2]))
                .is_err()
        );
        assert!(
            MapItemDataS2C::decode(&mut PacketReader::new(&[1, 0, 0, 0, 2, 1, 0, 0, 1, 7]))
                .is_err()
        );
    }
    #[test]
    fn reject_unknown_stack_and_trailing() {
        assert!(SetCursorItemS2C::decode(&mut PacketReader::new(&[1, 7, 1, 0])).is_err());
        assert!(SetCursorItemS2C::decode(&mut PacketReader::new(&[0, 1])).is_err());
        assert!(PlaceGhostRecipeS2C::decode(&mut PacketReader::new(&[1, 5, 0])).is_err());
    }
    #[test]
    fn reject_invalid_map_name_and_decoration_id() {
        assert!(MapNameWire::literal(&"가".repeat(21846)).is_err());
        assert!(MapNameWire::read_literal(&mut PacketReader::new(&[8, 0, 1, 0xff])).is_err());
        assert!(MapNameWire::read_literal(&mut PacketReader::new(&[10, 0])).is_err());
        // minecraft:map_decoration_type has 40 entries (0..40): accept 39, reject 40 & -1.
        let ok_dec = MapItemDataS2C {
            map_id: 1,
            scale: 0,
            locked: false,
            decorations: Some(vec![MapDecorationWire {
                icon_type: 39,
                x: 0,
                z: 0,
                rot: 0,
                name: None,
            }]),
            color_patch: None,
        };
        let mut b = BytesMut::new();
        ok_dec.encode(&mut b).unwrap();
        assert_eq!(
            MapItemDataS2C::decode(&mut PacketReader::new(&b)).unwrap(),
            ok_dec
        );
        assert!(
            MapItemDataS2C::decode(&mut PacketReader::new(&[1, 0, 0, 1, 1, 40, 0, 0, 0, 0, 0]))
                .is_err()
        );
        let bad_dec = MapItemDataS2C {
            map_id: 1,
            scale: 0,
            locked: false,
            decorations: Some(vec![MapDecorationWire {
                icon_type: 40,
                x: 0,
                z: 0,
                rot: 0,
                name: None,
            }]),
            color_patch: None,
        };
        assert!(bad_dec.encode(&mut BytesMut::new()).is_err());
    }
    #[test]
    fn reject_wrong_stack_context() {
        let stack = ItemStack::Present {
            item_id: 7,
            count: 1,
            patch: DataComponentPatch::default(),
        };
        let contents = StackWire::from_stack(StackUse::MerchantResult, &stack).unwrap();
        let mut b = BytesMut::from(&b"old"[..]);
        assert!(SetCursorItemS2C { contents }.encode(&mut b).is_err());
        assert_eq!(&b[..], b"old");
    }
    #[test]
    fn ids_expected() {
        assert_eq!(
            [
                MerchantOffersS2C::PACKET_ID,
                PlaceGhostRecipeS2C::PACKET_ID,
                SetCursorItemS2C::PACKET_ID,
                SetPlayerInventoryS2C::PACKET_ID,
                MapItemDataS2C::PACKET_ID
            ],
            [53, 64, 98, 110, 52]
        );
    }
}

#[cfg(test)]
mod s8i_items_recipe_tests {
    use super::*;
    use crate::packets::play_s2c_recipes_tags::{
        AnonymousCompound, RecipeBookAddS2C, RecipeBookEntry, TagQueryS2C,
    };

    #[test]
    fn s8i_play_s2c_items_trade_map_and_recipes_tags_263_roundtrip() {
        let rich = b"\x0a\x08\x00\x04text\x00\x01A\x01\x00\x04bold\x01\x00";
        let name = MapNameWire::from_text_bytes(rich).unwrap();
        let p = MapItemDataS2C {
            map_id: 300,
            scale: 2,
            locked: true,
            decorations: Some(vec![MapDecorationWire {
                icon_type: 39,
                x: -1,
                z: 2,
                rot: 3,
                name: Some(name.clone()),
            }]),
            color_patch: Some(MapPatchWire {
                columns: 2,
                rows: 1,
                start_x: 5,
                start_y: 6,
                data: vec![7, 8],
            }),
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        let mut expected = vec![0xac, 2, 2, 1, 1, 1, 39, 255, 2, 3, 1];
        expected.extend_from_slice(rich);
        expected.extend_from_slice(&[2, 1, 5, 6, 2, 7, 8]);
        assert_eq!(&b[..], expected.as_slice());
        assert_eq!(
            MapItemDataS2C::decode(&mut PacketReader::new(&b)).unwrap(),
            p
        );
        for cut in 0..b.len() {
            assert!(MapItemDataS2C::decode(&mut PacketReader::new(&b[..cut])).is_err());
        }
        let display = RecipeDisplayWire::Stonecutter {
            input: SlotDisplayWire::SmithingTrim {
                base: Box::new(SlotDisplayWire::Item(1)),
                material: Box::new(SlotDisplayWire::Item(7)),
                pattern: TrimPatternWire::Direct {
                    asset_id: Identifier::minecraft("sentry").unwrap(),
                    description: name,
                    decal: true,
                },
            },
            result: SlotDisplayWire::Item(7),
            station: SlotDisplayWire::Empty,
        };
        let p = RecipeBookAddS2C::new(
            vec![RecipeBookEntry {
                display_id: 9,
                display,
                group: None,
                category_id: 0,
                requirements: None,
                flags: 3,
            }],
            true,
        )
        .unwrap();
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert!(b.windows(rich.len()).any(|w| w == rich));
        let q = RecipeBookAddS2C::decode_body(&mut PacketReader::new(&b)).unwrap();
        assert_eq!(q.entries(), p.entries());
        assert_eq!(q.replace(), p.replace());
        let mut again = BytesMut::new();
        q.encode(&mut again).unwrap();
        assert_eq!(b, again);
        // TagQuery nullable compound uses an anonymous root, no length or BOOL.
        let tag = b"\x0a\x08\x00\x01k\x00\x01v\x00";
        let p = TagQueryS2C {
            transaction_id: 128,
            tag: Some(AnonymousCompound::new_checked(tag).unwrap()),
        };
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        assert_eq!(&b[..2], &[0x80, 1]);
        assert_eq!(&b[2..], tag);
        let q = TagQueryS2C::decode_body(&mut PacketReader::new(&b)).unwrap();
        assert_eq!(q.tag.unwrap().as_network_nbt(), tag);
    }
}
