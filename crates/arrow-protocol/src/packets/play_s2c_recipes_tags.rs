#![forbid(unsafe_code)]
//! Protocol 777 Play S2C recipe, tag and advancement-tab bodies.
//! Pinned Java composite/getter/registry evidence determines exact layout.
//! Shared typed display/holder-set codecs fail closed on unsupported
//! transitive ItemStack components or rich direct trim Component.
//! Tag IDs are wire values; actual negotiated registry membership and
//! recipe snapshot publication remain native owner decisions.
use crate::generated::registries::item;
use crate::packets::nested_codecs_verified_b::{
    RecipeBookSettingsWire, TagEntryWire, TagNetworkPayloadWire,
};
use crate::packets::play_s2c_items_trade_map::{
    ItemHolderSetWire, RecipeDisplayWire, RecipeWireBudget, SlotDisplayWire,
};
use crate::{
    generated::packet_ids::play,
    packets::ClientboundPacket,
    state::ProtocolState,
    types::{Identifier, PacketReader, PacketWriter, ProtocolError, ProtocolResult},
};
use bytes::BytesMut;
use std::collections::BTreeSet;
type R<T> = ProtocolResult<T>;
const MAX_BODY: usize = 2 * 1024 * 1024;
const MAX_ENTRIES: usize = 4096;
const MAX_REGISTRIES: usize = 1024;
const MAX_UTF: usize = 32767;
const MAX_ELEMENTS: usize = 262_144;
const MAX_DEPTH: usize = 32;
const MAX_NBT: usize = 1024 * 1024;
const MAX_NBT_NODES: usize = 65_536;
// All these limits are local admission policy, not claimed Mojang defaults.
fn bad(kind: &'static str, value: i32) -> ProtocolError {
    ProtocolError::InvalidDiscriminant { kind, value }
}
fn bound(n: usize, max: usize) -> R<usize> {
    if n > max {
        Err(ProtocolError::LengthExceedsLimit { len: n, max })
    } else {
        Ok(n)
    }
}
fn invalid(kind: &'static str) -> ProtocolError {
    bad(kind, -1)
}
fn start(r: &PacketReader<'_>) -> R<()> {
    bound(r.remaining(), MAX_BODY).map(|_| ())
}
fn end(r: &PacketReader<'_>, id: i32) -> R<()> {
    if r.is_empty() {
        Ok(())
    } else {
        Err(ProtocolError::TrailingBytes {
            packet_id: id,
            remaining: r.remaining(),
        })
    }
}
fn atomic(b: &mut BytesMut, f: impl FnOnce(&mut PacketWriter<'_>) -> R<()>) -> R<()> {
    let mut tmp = BytesMut::new();
    f(&mut PacketWriter::new(&mut tmp))?;
    bound(tmp.len(), MAX_BODY)?;
    b.extend_from_slice(&tmp);
    Ok(())
}
fn var(r: &mut PacketReader<'_>) -> R<i32> {
    let mut v = 0u32;
    for i in 0..5 {
        let b = r.read_u8()?;
        if i == 4 && b & 0xf0 != 0 {
            return Err(ProtocolError::VarIntTooLong);
        }
        v |= u32::from(b & 127) << (7 * i);
        if b & 128 == 0 {
            if i != 0 && b == 0 {
                return Err(invalid("noncanonical VarInt"));
            }
            return Ok(v as i32);
        }
    }
    Err(ProtocolError::VarIntTooLong)
}
fn nn(v: i32) -> R<i32> {
    if v < 0 {
        Err(bad("negative registry/display ID", v))
    } else {
        Ok(v)
    }
}
fn len(r: &mut PacketReader<'_>, max: usize) -> R<usize> {
    let n = var(r)?;
    if n < 0 {
        return Err(ProtocolError::NegativeLength(n));
    }
    bound(n as usize, max)
}
fn count(w: &mut PacketWriter<'_>, n: usize, max: usize) -> R<()> {
    w.write_varint(bound(n, max)? as i32);
    Ok(())
}
fn boolean(r: &mut PacketReader<'_>) -> R<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        v => Err(bad("boolean", v.into())),
    }
}
fn id_valid(id: &Identifier) -> R<()> {
    let s = id.as_str();
    if s.len() > MAX_UTF * 3 || s.encode_utf16().count() > MAX_UTF {
        return Err(ProtocolError::StringTooLong {
            len: s.len(),
            max: MAX_UTF * 3,
            max_chars: MAX_UTF,
        });
    }
    Ok(())
}
fn get_id(r: &mut PacketReader<'_>) -> R<Identifier> {
    let n = len(r, MAX_UTF * 3)?;
    let s = std::str::from_utf8(r.read_bytes(n)?)?;
    if s.encode_utf16().count() > MAX_UTF {
        return Err(ProtocolError::StringTooLong {
            len: n,
            max: MAX_UTF * 3,
            max_chars: MAX_UTF,
        });
    }
    let v = Identifier::parse(s)?;
    id_valid(&v)?;
    Ok(v)
}
fn put_id(w: &mut PacketWriter<'_>, v: &Identifier) -> R<()> {
    id_valid(v)?;
    let s = v.as_str();
    count(w, s.len(), MAX_UTF * 3)?;
    w.write_slice(s.as_bytes());
    Ok(())
}
fn raw(w: &mut PacketWriter<'_>, b: &[u8]) -> R<()> {
    bound(b.len(), MAX_BODY)?;
    let total = w
        .inner_mut()
        .len()
        .checked_add(b.len())
        .ok_or(invalid("wire length overflow"))?;
    bound(total, MAX_BODY)?;
    w.write_slice(b);
    Ok(())
}
fn list_count(r: &mut PacketReader<'_>, max: usize) -> R<usize> {
    // Every supported/verified list item must consume at least one byte.
    let n = len(r, max)?;
    bound(n, r.remaining())
}

// A wire codec does not create or authenticate a recipient registry or
// recipe generation; native send/interaction ownership is separate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegistryProfile {
    pub registry_generation: u64,
    pub recipe_generation: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecipeBookFlags {
    pub open: bool,
    pub filtering: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecipeBookSettings {
    pub crafting: RecipeBookFlags,
    pub furnace: RecipeBookFlags,
    pub blast_furnace: RecipeBookFlags,
    pub smoker: RecipeBookFlags,
}
impl RecipeBookSettings {
    fn ordered(&self) -> [RecipeBookFlags; 4] {
        [self.crafting, self.furnace, self.blast_furnace, self.smoker]
    }
    fn wire(&self) -> [u8; 8] {
        let a = self.ordered();
        let mut out = [0; 8];
        for (i, v) in a.iter().enumerate() {
            out[2 * i] = u8::from(v.open);
            out[2 * i + 1] = u8::from(v.filtering);
        }
        out
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecipeUpdateCounts {
    pub property_sets: usize,
    pub stonecutter_recipes: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TagPayloadCounts {
    pub tags: usize,
    pub members: usize,
}
// RecipeDisplayEntry.<clinit> @0 ID, @8 display, @16 OPTIONAL_VAR_INT,
// @24 category registry, @35 Ingredient.CONTENTS + list + optional.
// Bootstrap getter handles confirm that order. Entry then adds BYTE flags
// FLAG_NOTIFICATION=1, FLAG_HIGHLIGHT=2. Unsupported transitive DCP or
// rich direct trim Component fails closed in the shared display parser.
#[derive(Clone, Debug, PartialEq)]
pub struct RecipeBookEntry {
    pub display_id: i32,
    pub display: RecipeDisplayWire,
    pub group: Option<i32>,
    pub category_id: i32,
    pub requirements: Option<Vec<ItemHolderSetWire>>,
    pub flags: u8,
}
impl RecipeBookEntry {
    pub fn display_id(&self) -> i32 {
        self.display_id
    }
    fn category(id: i32) -> R<i32> {
        // 26.3 pinned recipe_book_category registry has 13 entries.
        if (0..13).contains(&id) {
            Ok(id)
        } else {
            Err(bad("recipe book category", id))
        }
    }
    fn flags(v: u8) -> R<u8> {
        if v & !3 == 0 {
            Ok(v)
        } else {
            Err(bad("recipe book entry flags", i32::from(v)))
        }
    }
    fn read(r: &mut PacketReader<'_>, b: &mut RecipeWireBudget) -> R<Self> {
        let display_id = nn(var(r)?)?;
        let display = RecipeDisplayWire::read(r, b)?;
        let group = match nn(var(r)?)? {
            0 => None,
            v => Some(v - 1),
        };
        let category_id = Self::category(var(r)?)?;
        let requirements = if boolean(r)? {
            let n = list_count(r, MAX_ENTRIES)?;
            let mut values = Vec::with_capacity(n.min(256));
            for _ in 0..n {
                let v = ItemHolderSetWire::read(r, b)?;
                v.ingredient()?;
                values.push(v);
            }
            Some(values)
        } else {
            None
        };
        let flags = Self::flags(r.read_u8()?)?;
        Ok(Self {
            display_id,
            display,
            group,
            category_id,
            requirements,
            flags,
        })
    }
    fn put(&self, w: &mut PacketWriter<'_>, b: &mut RecipeWireBudget) -> R<()> {
        w.write_varint(nn(self.display_id)?);
        self.display.put(w, b)?;
        w.write_varint(match self.group {
            None => 0,
            Some(v) => nn(v)?
                .checked_add(1)
                .ok_or(invalid("recipe group overflow"))?,
        });
        w.write_varint(Self::category(self.category_id)?);
        w.write_bool(self.requirements.is_some());
        if let Some(values) = &self.requirements {
            count(w, values.len(), MAX_ENTRIES)?;
            for v in values {
                v.ingredient()?;
                v.put(w, b)?;
                bound(w.inner_mut().len(), MAX_BODY)?;
            }
        }
        w.write_u8(Self::flags(self.flags)?);
        Ok(())
    }
}
pub struct RecipeBookAddS2C {
    entries: Vec<RecipeBookEntry>,
    replace: bool,
}
impl RecipeBookAddS2C {
    pub fn empty(replace: bool) -> Self {
        Self {
            entries: Vec::new(),
            replace,
        }
    }
    pub fn new(entries: Vec<RecipeBookEntry>, replace: bool) -> R<Self> {
        bound(entries.len(), MAX_ENTRIES)?;
        let mut ids = BTreeSet::new();
        for e in &entries {
            nn(e.display_id)?;
            if !ids.insert(e.display_id) {
                return Err(invalid("duplicate add display ID"));
            }
        }
        Ok(Self { entries, replace })
    }
    pub fn entries(&self) -> &[RecipeBookEntry] {
        &self.entries
    }
    pub fn replace(&self) -> bool {
        self.replace
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        start(r)?;
        let n = list_count(r, MAX_ENTRIES)?;
        let mut b = RecipeWireBudget::new();
        let mut entries = Vec::with_capacity(n.min(256));
        for _ in 0..n {
            entries.push(RecipeBookEntry::read(r, &mut b)?);
        }
        let replace = boolean(r)?;
        end(r, Self::PACKET_ID)?;
        Self::new(entries, replace)
    }
}
impl ClientboundPacket for RecipeBookAddS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::RECIPE_BOOK_ADD;
    fn encode(&self, out: &mut BytesMut) -> R<()> {
        atomic(out, |w| {
            let mut b = RecipeWireBudget::new();
            count(w, self.entries.len(), MAX_ENTRIES)?;
            for e in &self.entries {
                e.put(w, &mut b)?;
                bound(w.inner_mut().len(), MAX_BODY)?;
            }
            w.write_bool(self.replace);
            Ok(())
        })
    }
}

// RecipeDisplayId.<clinit> @0 VAR_INT, Remove wraps its list codec.
// RecipeBookSettings.<clinit> @0/8/16/24 TypeSettings and bootstrap
// getters 5..8 map crafting/furnace/blastFurnace/smoker in that order.
// TypeSettings.<clinit> @52/60 BOOL with open/filtering getter bindings.
pub struct RecipeBookRemoveS2C {
    recipe_ids: Vec<i32>,
}
impl RecipeBookRemoveS2C {
    pub fn empty() -> Self {
        Self {
            recipe_ids: Vec::new(),
        }
    }
    pub fn new(ids: Vec<i32>) -> R<Self> {
        bound(ids.len(), MAX_ENTRIES)?;
        let mut seen = BTreeSet::new();
        for &id in &ids {
            nn(id)?;
            if !seen.insert(id) {
                return Err(invalid("duplicate remove display ID"));
            }
        }
        Ok(Self { recipe_ids: ids })
    }
    pub fn recipe_ids(&self) -> &[i32] {
        &self.recipe_ids
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        start(r)?;
        let n = list_count(r, MAX_ENTRIES)?;
        let mut ids = Vec::with_capacity(n);
        for _ in 0..n {
            ids.push(nn(var(r)?)?);
        }
        end(r, Self::PACKET_ID)?;
        Self::new(ids)
    }
}
impl ClientboundPacket for RecipeBookRemoveS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::RECIPE_BOOK_REMOVE;
    fn encode(&self, b: &mut BytesMut) -> R<()> {
        atomic(b, |w| {
            count(w, self.recipe_ids.len(), MAX_ENTRIES)?;
            for &id in &self.recipe_ids {
                w.write_varint(id);
            }
            Ok(())
        })
    }
}

pub struct RecipeBookSettingsS2C {
    settings: RecipeBookSettings,
}
impl RecipeBookSettingsS2C {
    pub fn new(settings: RecipeBookSettings) -> Self {
        Self { settings }
    }
    pub fn settings(&self) -> RecipeBookSettings {
        self.settings
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        start(r)?;
        let [crafting, furnace, blast_furnace, smoker] = RecipeBookSettingsWire::read_from(r)?
            .slots
            .map(|v| RecipeBookFlags {
                open: v.first,
                filtering: v.second,
            });
        end(r, Self::PACKET_ID)?;
        Ok(Self::new(RecipeBookSettings {
            crafting,
            furnace,
            blast_furnace,
            smoker,
        }))
    }
}
impl ClientboundPacket for RecipeBookSettingsS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::RECIPE_BOOK_SETTINGS;
    fn encode(&self, b: &mut BytesMut) -> R<()> {
        atomic(b, |w| raw(w, &self.settings.wire()))
    }
}

// UpdateRecipes.<clinit> @8 ResourceKey Identifier, @11 RecipePropertySet
// (list of Item holderRegistry IDs), @14 map; @22 SingleInputSet.noRecipeCodec
// = list of SingleInputEntry(Ingredient.CONTENTS + SelectableRecipe.noRecipeCodec)
// with SlotDisplay only, no Recipe id. This deliberately shares the actual
// recipe display/holder-set decoder, including its explicit DCP limitations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecipePropertySetWire {
    pub key: Identifier,
    pub items: Vec<i32>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct StonecutterRecipeWire {
    pub input: ItemHolderSetWire,
    pub result: SlotDisplayWire,
}
pub struct UpdateRecipesS2C {
    pub property_sets: Vec<RecipePropertySetWire>,
    pub stonecutter_recipes: Vec<StonecutterRecipeWire>,
}
impl UpdateRecipesS2C {
    pub fn counts(&self) -> RecipeUpdateCounts {
        RecipeUpdateCounts {
            property_sets: self.property_sets.len(),
            stonecutter_recipes: self.stonecutter_recipes.len(),
        }
    }
    fn item(id: i32) -> R<i32> {
        if item::by_id(id).is_some() {
            Ok(id)
        } else {
            Err(bad("unknown recipe property item", id))
        }
    }
    fn validate_properties(values: &[RecipePropertySetWire]) -> R<()> {
        bound(values.len(), MAX_ENTRIES)?;
        let mut keys = BTreeSet::new();
        let mut total = 0usize;
        for v in values {
            id_valid(&v.key)?;
            if !keys.insert(v.key.as_str()) {
                return Err(invalid("duplicate recipe property set"));
            }
            bound(v.items.len(), MAX_ENTRIES)?;
            total = total
                .checked_add(v.items.len())
                .ok_or(invalid("recipe property count overflow"))?;
            bound(total, MAX_ELEMENTS)?;
            let mut ids = BTreeSet::new();
            for &id in &v.items {
                Self::item(id)?;
                if !ids.insert(id) {
                    return Err(invalid("duplicate recipe property item"));
                }
            }
        }
        Ok(())
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        start(r)?;
        let n = list_count(r, MAX_ENTRIES)?;
        let mut property_sets = Vec::with_capacity(n.min(256));
        let mut total = 0usize;
        for _ in 0..n {
            let key = get_id(r)?;
            let m = list_count(r, MAX_ENTRIES)?;
            total = total
                .checked_add(m)
                .ok_or(invalid("recipe property count overflow"))?;
            bound(total, MAX_ELEMENTS)?;
            let mut items = Vec::with_capacity(m.min(256));
            for _ in 0..m {
                items.push(Self::item(var(r)?)?);
            }
            property_sets.push(RecipePropertySetWire { key, items });
        }
        Self::validate_properties(&property_sets)?;
        let m = list_count(r, MAX_ENTRIES)?;
        let mut stonecutter_recipes = Vec::with_capacity(m.min(256));
        let mut b = RecipeWireBudget::new();
        for _ in 0..m {
            let input = ItemHolderSetWire::read(r, &mut b)?;
            input.ingredient()?;
            let result = SlotDisplayWire::read(r, &mut b, 0)?;
            stonecutter_recipes.push(StonecutterRecipeWire { input, result });
        }
        end(r, Self::PACKET_ID)?;
        Ok(Self {
            property_sets,
            stonecutter_recipes,
        })
    }
}
impl ClientboundPacket for UpdateRecipesS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::UPDATE_RECIPES;
    fn encode(&self, out: &mut BytesMut) -> R<()> {
        Self::validate_properties(&self.property_sets)?;
        atomic(out, |w| {
            count(w, self.property_sets.len(), MAX_ENTRIES)?;
            for p in &self.property_sets {
                put_id(w, &p.key)?;
                count(w, p.items.len(), MAX_ENTRIES)?;
                for &id in &p.items {
                    w.write_varint(id);
                }
                bound(w.inner_mut().len(), MAX_BODY)?;
            }
            count(w, self.stonecutter_recipes.len(), MAX_ENTRIES)?;
            let mut b = RecipeWireBudget::new();
            for entry in &self.stonecutter_recipes {
                entry.input.ingredient()?;
                entry.input.put(w, &mut b)?;
                entry.result.put(w, &mut b, 0)?;
                bound(w.inner_mut().len(), MAX_BODY)?;
            }
            Ok(())
        })
    }
}

// UpdateTags.<clinit> @5 ResourceKey.REGISTRY_STREAM_CODEC (Identifier),
// @8 NetworkPayload, @11 ByteBufCodecs.map. Registry IDs remain the
// negotiated registry's raw IDs: this parser checks their syntax, not
// whether the recipient's independently supplied registry has that ID.
pub struct RegistryTags {
    key: Identifier,
    payload: TagNetworkPayloadWire,
}
impl RegistryTags {
    pub fn new(key: Identifier, tags: Vec<TagEntryWire>) -> R<Self> {
        id_valid(&key)?;
        Ok(Self {
            key,
            payload: TagNetworkPayloadWire::new(tags)?,
        })
    }
    pub fn key(&self) -> &Identifier {
        &self.key
    }
    pub fn tags(&self) -> &[TagEntryWire] {
        self.payload.entries()
    }
    pub fn counts(&self) -> TagPayloadCounts {
        TagPayloadCounts {
            tags: self.tags().len(),
            members: self.payload.members(),
        }
    }
}
pub struct UpdateTagsS2C {
    registries: Vec<RegistryTags>,
}
impl UpdateTagsS2C {
    pub fn empty() -> Self {
        Self {
            registries: Vec::new(),
        }
    }
    pub fn new(registries: Vec<RegistryTags>) -> R<Self> {
        bound(registries.len(), MAX_REGISTRIES)?;
        let (mut keys, mut tags, mut members) = (BTreeSet::new(), 0usize, 0usize);
        for r in &registries {
            id_valid(r.key())?;
            if !keys.insert(r.key().as_str()) {
                return Err(invalid("duplicate registry key"));
            }
            let c = r.counts();
            tags = tags
                .checked_add(c.tags)
                .ok_or(invalid("tag count overflow"))?;
            members = members
                .checked_add(c.members)
                .ok_or(invalid("tag member count overflow"))?;
            bound(tags, MAX_ELEMENTS)?;
            bound(members, MAX_ELEMENTS)?;
        }
        Ok(Self { registries })
    }
    pub fn registries(&self) -> &[RegistryTags] {
        &self.registries
    }
    // A packet body has no registry-generation field. A wire decode never
    // invents a host profile; callers bind the actual recipient separately.
    pub fn profile(&self) -> Option<RegistryProfile> {
        None
    }
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        start(r)?;
        let n = list_count(r, MAX_REGISTRIES)?;
        let mut registries = Vec::with_capacity(n.min(128));
        let (mut tags, mut members) = (0usize, 0usize);
        for _ in 0..n {
            let key = get_id(r)?;
            let payload = TagNetworkPayloadWire::read_from(r)?;
            tags = tags
                .checked_add(payload.entries().len())
                .ok_or(invalid("tag count overflow"))?;
            members = members
                .checked_add(payload.members())
                .ok_or(invalid("tag member count overflow"))?;
            bound(tags, MAX_ELEMENTS)?;
            bound(members, MAX_ELEMENTS)?;
            registries.push(RegistryTags { key, payload });
        }
        end(r, Self::PACKET_ID)?;
        Self::new(registries)
    }
}
impl ClientboundPacket for UpdateTagsS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::UPDATE_TAGS;
    fn encode(&self, b: &mut BytesMut) -> R<()> {
        atomic(b, |w| {
            count(w, self.registries.len(), MAX_REGISTRIES)?;
            for r in &self.registries {
                put_id(w, r.key())?;
                r.payload.put(w)?;
            }
            Ok(())
        })
    }
}

// SelectAdvancementsTab constructor @11 readNullable and write@10
// writeNullable over Identifier. Presence BOOL then Identifier convention;
// no additional advancement data or criteria serialized by this packet.
pub struct SelectAdvancementsTabS2C {
    pub tab: Option<Identifier>,
}
impl SelectAdvancementsTabS2C {
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        start(r)?;
        let tab = if boolean(r)? { Some(get_id(r)?) } else { None };
        end(r, play::clientbound::SELECT_ADVANCEMENTS_TAB)?;
        Ok(Self { tab })
    }
}
impl ClientboundPacket for SelectAdvancementsTabS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SELECT_ADVANCEMENTS_TAB;
    fn encode(&self, b: &mut BytesMut) -> R<()> {
        atomic(b, |w| {
            w.write_bool(self.tab.is_some());
            if let Some(id) = &self.tab {
                put_id(w, id)?;
            }
            Ok(())
        })
    }
}

// TagQuery constructor read@6 VarInt, @14 readNbt; write@5 VarInt,
// @14 writeNbt. Anonymous network NBT from earlier 26.3 supplied witness:
// root TAG_End(0) means null; root TAG_Compound(10) has no root name.
// No extra BOOL, no root name or length prefix. This bounded scanner
// preserves all bytes including unknown named fields, MUTF-8 strings and
// IEEE payload bits. It validates format only, not authorization or meaning.
fn nbt_error(s: &'static str) -> ProtocolError {
    ProtocolError::Nbt(s.to_owned())
}
fn mutf8(s: &[u8]) -> R<()> {
    let mut i = 0;
    let cont = |x: u8| x & 0xc0 == 0x80;
    while i < s.len() {
        let b = s[i];
        i += 1;
        match b {
            1..=0x7f => {}
            0xc0 => {
                if s.get(i) != Some(&0x80) {
                    return Err(nbt_error("invalid modified UTF-8 NUL"));
                }
                i += 1;
            }
            0xc2..=0xdf => {
                if !s.get(i).copied().is_some_and(cont) {
                    return Err(nbt_error("invalid modified UTF-8"));
                }
                i += 1;
            }
            0xe0..=0xef => {
                let a = *s.get(i).ok_or(nbt_error("truncated modified UTF-8"))?;
                let c = *s.get(i + 1).ok_or(nbt_error("truncated modified UTF-8"))?;
                if !cont(a) || !cont(c) || (b == 0xe0 && a < 0xa0) {
                    return Err(nbt_error("invalid modified UTF-8 sequence"));
                }
                i += 2; // Java UTF-16 code units, including surrogate units.
            }
            _ => return Err(nbt_error("invalid modified UTF-8 lead")),
        }
    }
    Ok(())
}
struct NbtScan<'a> {
    r: PacketReader<'a>,
    nodes: usize,
}
impl<'a> NbtScan<'a> {
    fn take(&mut self, n: usize) -> R<&'a [u8]> {
        self.r.read_bytes(n)
    }
    fn string(&mut self) -> R<&'a [u8]> {
        let n = self.r.read_u16()? as usize;
        let s = self.take(n)?;
        mutf8(s)?;
        Ok(s)
    }
    fn n(&mut self) -> R<usize> {
        let n = self.r.read_i32()?;
        if n < 0 {
            return Err(ProtocolError::NegativeLength(n));
        }
        bound(n as usize, MAX_NBT)
    }
    fn array(&mut self, width: usize) -> R<()> {
        let n = self
            .n()?
            .checked_mul(width)
            .ok_or(nbt_error("NBT array length overflow"))?;
        bound(n, MAX_NBT)?;
        self.take(n)?;
        Ok(())
    }
    fn value(&mut self, kind: u8, depth: usize) -> R<()> {
        bound(depth, MAX_DEPTH)?;
        self.nodes = self
            .nodes
            .checked_sub(1)
            .ok_or(nbt_error("NBT node budget"))?;
        match kind {
            1 => {
                self.take(1)?;
            }
            2 => {
                self.take(2)?;
            }
            3 | 5 => {
                self.take(4)?;
            }
            4 | 6 => {
                self.take(8)?;
            }
            7 => self.array(1)?,
            8 => {
                self.string()?;
            }
            9 => {
                let element = self.r.read_u8()?;
                let n = self.n()?;
                bound(n, self.nodes)?;
                if element > 12 || (element == 0 && n != 0) {
                    return Err(nbt_error("invalid NBT list kind"));
                }
                for _ in 0..n {
                    self.value(element, depth + 1)?;
                }
            }
            10 => {
                let mut names = BTreeSet::new();
                loop {
                    let child = self.r.read_u8()?;
                    if child == 0 {
                        break;
                    }
                    if child > 12 {
                        return Err(nbt_error("invalid NBT compound kind"));
                    }
                    if self.nodes == 0 {
                        return Err(nbt_error("NBT node budget"));
                    }
                    let key = self.string()?;
                    if !names.insert(key) {
                        return Err(nbt_error("duplicate NBT compound name"));
                    }
                    self.value(child, depth + 1)?;
                }
            }
            11 => self.array(4)?,
            12 => self.array(8)?,
            _ => return Err(nbt_error("invalid NBT tag type")),
        }
        Ok(())
    }
}
pub struct AnonymousCompound {
    wire: Vec<u8>,
}
impl AnonymousCompound {
    pub fn as_network_nbt(&self) -> &[u8] {
        &self.wire
    }
    pub fn new_checked(bytes: &[u8]) -> R<Self> {
        bound(bytes.len(), MAX_NBT)?;
        let mut r = PacketReader::new(bytes);
        let v = Self::read_optional(&mut r)?.ok_or(nbt_error("expected compound, found null"))?;
        end(&r, play::clientbound::TAG_QUERY)?;
        Ok(v)
    }
    fn read_optional(r: &mut PacketReader<'_>) -> R<Option<Self>> {
        let bytes = r.remaining_slice();
        let limit = bytes.len().min(MAX_NBT);
        let mut s = NbtScan {
            r: PacketReader::new(&bytes[..limit]),
            nodes: MAX_NBT_NODES,
        };
        match s.r.read_u8()? {
            0 => {
                r.read_bytes(1)?;
                Ok(None)
            }
            10 => {
                s.value(10, 0)?;
                let used = limit - s.r.remaining();
                Ok(Some(Self {
                    wire: r.read_bytes(used)?.to_vec(),
                }))
            }
            _ => Err(nbt_error("TagQuery root must be compound or end")),
        }
    }
}
pub struct TagQueryS2C {
    pub transaction_id: i32,
    pub tag: Option<AnonymousCompound>,
}
impl TagQueryS2C {
    pub fn decode_body(r: &mut PacketReader<'_>) -> R<Self> {
        start(r)?;
        let transaction_id = var(r)?;
        let tag = AnonymousCompound::read_optional(r)?;
        end(r, play::clientbound::TAG_QUERY)?;
        Ok(Self {
            transaction_id,
            tag,
        })
    }
}
impl ClientboundPacket for TagQueryS2C {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::TAG_QUERY;
    fn encode(&self, b: &mut BytesMut) -> R<()> {
        atomic(b, |w| {
            w.write_varint(self.transaction_id);
            match &self.tag {
                Some(t) => raw(w, &t.wire),
                None => {
                    w.write_u8(0);
                    Ok(())
                }
            }
        })
    }
}

// Integration: compare RegistryProfile to immutable connection registry/
// recipe tables at enqueue AND generation fence; no construction of this
// packet proves transport, client ACK, unlock, tag publication or world
// mutation. TagQuery must match an authenticated pending transaction and
// native permission/redaction rules; SelectAdvancementsTab must select an
// authorized visible advancement. Do not use empty Replace/Add/Tags to
// pretend an unsupported nonempty native snapshot succeeded.
#[cfg(test)]
mod tests {
    use super::*;
    fn encoded(p: &impl ClientboundPacket) -> Vec<u8> {
        let mut b = BytesMut::new();
        p.encode(&mut b).unwrap();
        b.to_vec()
    }
    #[test]
    fn add_roundtrip() {
        let p = RecipeBookAddS2C::empty(true);
        assert_eq!(encoded(&p), [0, 1]);
        assert!(
            RecipeBookAddS2C::decode_body(&mut PacketReader::new(&encoded(&p)))
                .unwrap()
                .replace()
        );
        let p = RecipeBookAddS2C::new(
            vec![RecipeBookEntry {
                display_id: 3,
                display: RecipeDisplayWire::Stonecutter {
                    input: SlotDisplayWire::Item(1),
                    result: SlotDisplayWire::Item(7),
                    station: SlotDisplayWire::Empty,
                },
                group: Some(4),
                category_id: 10,
                requirements: Some(vec![ItemHolderSetWire::Direct(vec![1])]),
                flags: 3,
            }],
            false,
        )
        .unwrap();
        let bytes = encoded(&p);
        assert_eq!(bytes, [1, 3, 3, 4, 1, 4, 7, 0, 5, 10, 1, 1, 2, 1, 3, 0]);
        let q = RecipeBookAddS2C::decode_body(&mut PacketReader::new(&bytes)).unwrap();
        assert_eq!(q.entries(), p.entries());
        assert_eq!(encoded(&q), bytes);
        for cut in 0..bytes.len() {
            assert!(RecipeBookAddS2C::decode_body(&mut PacketReader::new(&bytes[..cut])).is_err());
        }
        let mut bad = bytes.clone();
        bad[14] = 4;
        assert!(RecipeBookAddS2C::decode_body(&mut PacketReader::new(&bad)).is_err());
    }
    #[test]
    fn remove_roundtrip() {
        let p = RecipeBookRemoveS2C::new(vec![0, 128, 16384]).unwrap();
        let bytes = encoded(&p);
        assert_eq!(bytes, [3, 0, 0x80, 1, 0x80, 0x80, 1]);
        let p = RecipeBookRemoveS2C::decode_body(&mut PacketReader::new(&bytes)).unwrap();
        assert_eq!(p.recipe_ids(), &[0, 128, 16384]);
        assert_eq!(encoded(&p), bytes);
        for cut in 0..bytes.len() {
            assert!(
                RecipeBookRemoveS2C::decode_body(&mut PacketReader::new(&bytes[..cut])).is_err()
            );
        }
        assert!(RecipeBookRemoveS2C::new(vec![-1]).is_err());
        assert!(RecipeBookRemoveS2C::new(vec![1, 1]).is_err());
        assert!(RecipeBookRemoveS2C::decode_body(&mut PacketReader::new(&[2, 1, 1])).is_err());
        assert!(RecipeBookRemoveS2C::decode_body(&mut PacketReader::new(&[1, 0, 0])).is_err());
    }
    #[test]
    fn settings_roundtrip() {
        let bytes = [1, 0, 0, 1, 1, 1, 0, 0];
        let p = RecipeBookSettingsS2C::decode_body(&mut PacketReader::new(&bytes)).unwrap();
        assert_eq!(
            p.settings(),
            RecipeBookSettings {
                crafting: RecipeBookFlags {
                    open: true,
                    filtering: false
                },
                furnace: RecipeBookFlags {
                    open: false,
                    filtering: true
                },
                blast_furnace: RecipeBookFlags {
                    open: true,
                    filtering: true
                },
                smoker: RecipeBookFlags {
                    open: false,
                    filtering: false
                },
            }
        );
        assert_eq!(encoded(&p), bytes);
        assert_eq!(encoded(&RecipeBookSettingsS2C::new(p.settings())), bytes);
        for cut in 0..bytes.len() {
            assert!(
                RecipeBookSettingsS2C::decode_body(&mut PacketReader::new(&bytes[..cut])).is_err()
            );
        }
        let mut bad = bytes;
        bad[7] = 2;
        assert!(RecipeBookSettingsS2C::decode_body(&mut PacketReader::new(&bad)).is_err());
        let mut trailing = bytes.to_vec();
        trailing.push(0);
        assert!(RecipeBookSettingsS2C::decode_body(&mut PacketReader::new(&trailing)).is_err());
    }
    #[test]
    fn update_recipes_roundtrip() {
        let empty = UpdateRecipesS2C::decode_body(&mut PacketReader::new(&[0, 0])).unwrap();
        assert_eq!(encoded(&empty), [0, 0]);
        let p = UpdateRecipesS2C {
            property_sets: vec![RecipePropertySetWire {
                key: Identifier::parse("test:set").unwrap(),
                items: vec![1, 7],
            }],
            stonecutter_recipes: vec![StonecutterRecipeWire {
                input: ItemHolderSetWire::Direct(vec![1]),
                result: SlotDisplayWire::Item(7),
            }],
        };
        let bytes = encoded(&p);
        assert_eq!(bytes, b"\x01\x08test:set\x02\x01\x07\x01\x02\x01\x04\x07");
        let q = UpdateRecipesS2C::decode_body(&mut PacketReader::new(&bytes)).unwrap();
        assert_eq!(q.property_sets, p.property_sets);
        assert_eq!(q.stonecutter_recipes, p.stonecutter_recipes);
        assert_eq!(encoded(&q), bytes);
        for cut in 0..bytes.len() {
            assert!(UpdateRecipesS2C::decode_body(&mut PacketReader::new(&bytes[..cut])).is_err());
        }
        let mut extra = bytes.clone();
        extra.push(0);
        assert!(UpdateRecipesS2C::decode_body(&mut PacketReader::new(&extra)).is_err());
        assert!(UpdateRecipesS2C::decode_body(&mut PacketReader::new(&[0, 1, 1, 4, 7])).is_err()); // empty direct Ingredient
    }
    #[test]
    fn update_tags_roundtrip() {
        let p = UpdateTagsS2C::decode_body(&mut PacketReader::new(&[0])).unwrap();
        assert_eq!(encoded(&p), [0]);
        let bytes = b"\x01\x0fminecraft:block\x01\x03x:t\x02\x00\xac\x02";
        let p = UpdateTagsS2C::decode_body(&mut PacketReader::new(bytes)).unwrap();
        assert_eq!(p.registries()[0].key().as_str(), "minecraft:block");
        assert_eq!(p.registries()[0].tags()[0].ids(), &[0, 300]);
        assert_eq!(encoded(&p), bytes);
        for cut in 0..bytes.len() {
            assert!(UpdateTagsS2C::decode_body(&mut PacketReader::new(&bytes[..cut])).is_err());
        }
        let mut bad = bytes.to_vec();
        bad.push(0);
        assert!(UpdateTagsS2C::decode_body(&mut PacketReader::new(&bad)).is_err());
        assert!(
            UpdateTagsS2C::decode_body(&mut PacketReader::new(b"\x02\x03x:r\x00\x03x:r\x00"))
                .is_err()
        );
    }
    #[test]
    fn advancement_tab_roundtrip() {
        let none = SelectAdvancementsTabS2C { tab: None };
        assert_eq!(encoded(&none), [0]);
        assert!(
            SelectAdvancementsTabS2C::decode_body(&mut PacketReader::new(&[0]))
                .unwrap()
                .tab
                .is_none()
        );
        let p = SelectAdvancementsTabS2C {
            tab: Some(Identifier::minecraft("story/root").unwrap()),
        };
        let bytes = encoded(&p);
        let q = SelectAdvancementsTabS2C::decode_body(&mut PacketReader::new(&bytes)).unwrap();
        assert_eq!(q.tab.as_ref().unwrap().as_str(), "minecraft:story/root");
        assert_eq!(encoded(&q), bytes);
    }
    #[test]
    fn tag_query_roundtrip() {
        let p = TagQueryS2C {
            transaction_id: 128,
            tag: None,
        };
        let b = encoded(&p);
        assert_eq!(b, [0x80, 1, 0]);
        assert!(
            TagQueryS2C::decode_body(&mut PacketReader::new(&b))
                .unwrap()
                .tag
                .is_none()
        );
        // anonymous compound with named int x=7, compound end
        let wire = [10, 3, 0, 1, b'x', 0, 0, 0, 7, 0];
        let p = TagQueryS2C {
            transaction_id: -1,
            tag: Some(AnonymousCompound::new_checked(&wire).unwrap()),
        };
        let bytes = encoded(&p);
        let q = TagQueryS2C::decode_body(&mut PacketReader::new(&bytes)).unwrap();
        assert_eq!(q.transaction_id, -1);
        assert_eq!(q.tag.as_ref().unwrap().as_network_nbt(), &wire);
        assert_eq!(encoded(&q), bytes);
    }
    #[test]
    fn malformed_and_limits() {
        for body in [
            &[0xff, 0xff, 0xff, 0xff, 0x0f][..],
            &[0x80, 0][..],
            &[0x80, 0x80, 0x80, 0x80, 0x10][..],
            &[0x81, 0x20][..],
        ] {
            assert!(RecipeBookAddS2C::decode_body(&mut PacketReader::new(body)).is_err());
        }
        assert!(RecipeBookAddS2C::decode_body(&mut PacketReader::new(&[0, 2])).is_err());
        assert!(SelectAdvancementsTabS2C::decode_body(&mut PacketReader::new(&[0, 1])).is_err());
        assert!(TagQueryS2C::decode_body(&mut PacketReader::new(&[0, 0, 1])).is_err());
        assert!(
            AnonymousCompound::new_checked(&[10, 7, 0, 1, b'a', 0x7f, 0xff, 0xff, 0xff, 0])
                .is_err()
        );
        assert!(AnonymousCompound::new_checked(&[10, 8, 0, 1, b'a', 0, 1, 0, 0]).is_err());
        let mut deep = vec![10];
        for _ in 0..MAX_DEPTH + 1 {
            deep.extend_from_slice(&[10, 0, 0]);
        }
        deep.extend(std::iter::repeat_n(0, MAX_DEPTH + 2));
        assert!(AnonymousCompound::new_checked(&deep).is_err());
    }
    #[test]
    fn generated_ids() {
        assert_eq!(RecipeBookAddS2C::PACKET_ID, 75);
        assert_eq!(RecipeBookRemoveS2C::PACKET_ID, 76);
        assert_eq!(RecipeBookSettingsS2C::PACKET_ID, 77);
        assert_eq!(UpdateRecipesS2C::PACKET_ID, 136);
        assert_eq!(UpdateTagsS2C::PACKET_ID, 137);
        assert_eq!(SelectAdvancementsTabS2C::PACKET_ID, 87);
        assert_eq!(TagQueryS2C::PACKET_ID, 126);
    }
}
