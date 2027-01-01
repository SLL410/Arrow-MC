//! Play and Configuration dialog packets (`ShowDialog`, `ClearDialog`) verified against
//! Minecraft Java Edition 26.3 (Protocol 777) `server-26.3.jar`.
//!
//! Verified via `javap -c`:
//! - `ClientboundShowDialogPacket`:
//!   - Play (`play/clientbound/minecraft:show_dialog` = 143): `Dialog.STREAM_CODEC` =
//!     `ByteBufCodecs.holder(Registries.DIALOG, fromCodecWithRegistriesTrusted(DIRECT_CODEC))`
//!     (`VarInt(0)` + Network NBT for inline; `VarInt(id + 1)` for registry holder).
//!   - Configuration (`configuration/clientbound/minecraft:show_dialog` = 19):
//!     `Dialog.CONTEXT_FREE_STREAM_CODEC` = direct Network NBT without VarInt holder prefix.
//! - `ClientboundClearDialogPacket`:
//!   - Play (`142`) and Configuration (`18`): `StreamCodec.unit(INSTANCE)` (0-byte body).
//! - `CommonDialogData`, `Dialog.WIDTH_CODEC` (`1..=1024`), `TextInput`, `PlainMessage`,
//!   `ActionButton`, `NoticeDialog`, `MultiActionDialog`, `ConfirmationDialog`, `CustomAll`,
//!   `StaticAction`.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use bytes::BytesMut;

use super::chat_commands::wire::*;
use crate::generated::packet_ids::{configuration, play};
use crate::nbt::{NbtCompound, NbtTag};
use crate::packets::ClientboundPacket;
use crate::state::ProtocolState;
use crate::types::{PacketReader, PacketWriter, ProtocolError, ProtocolResult};

/// Maximum width allowed by `Dialog.WIDTH_CODEC` (`ExtraCodecs.intRange(1, 1024)`).
pub const MAX_DIALOG_WIDTH: i32 = 1024;

fn compound(fields: impl IntoIterator<Item = (String, NbtTag)>) -> NbtTag {
    let mut c = NbtCompound::new();
    for (k, v) in fields {
        c.insert(k, v);
    }
    NbtTag::Compound(c)
}

fn s(value: impl Into<String>) -> NbtTag {
    NbtTag::String(value.into())
}

fn b(value: bool) -> NbtTag {
    NbtTag::Byte(i8::from(value))
}

fn n(value: i32) -> NbtTag {
    NbtTag::Int(value)
}

fn put(fields: &mut BTreeMap<String, NbtTag>, k: &str, v: NbtTag) {
    fields.insert(k.into(), v);
}

fn err(msg: &str) -> ProtocolError {
    ProtocolError::Nbt(msg.into())
}

fn positive(v: i32, field: &'static str) -> ProtocolResult<()> {
    if v <= 0 { Err(bad(field, v)) } else { Ok(()) }
}

fn dialog_width(v: i32, field: &'static str) -> ProtocolResult<()> {
    if !(1..=MAX_DIALOG_WIDTH).contains(&v) {
        Err(bad(field, v))
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterAction {
    Close,
    None,
    WaitForResponse,
}

impl AfterAction {
    fn key(self) -> &'static str {
        match self {
            Self::Close => "close",
            Self::None => "none",
            Self::WaitForResponse => "wait_for_response",
        }
    }

    /// Mirrors `DialogAction.willUnpause()`.
    pub const fn will_unpause(self) -> bool {
        matches!(self, Self::Close | Self::WaitForResponse)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlainMessage {
    /// Text component (literal NBT string or structured component compound).
    pub contents: NbtTag,
    pub width: i32,
}

impl PlainMessage {
    fn to_nbt(&self) -> ProtocolResult<NbtTag> {
        dialog_width(self.width, "dialog body width")?;
        Ok(compound([
            ("type".into(), s("minecraft:plain_message")),
            ("contents".into(), self.contents.clone()),
            ("width".into(), n(self.width)),
        ]))
    }
}

/// MC 26.3 `ItemBody` (`minecraft:item`) dialog body element.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemBody {
    /// Item stack compound (`id`, `count`, optional `components`).
    pub item: NbtTag,
    pub description: Option<PlainMessage>,
    pub show_decorations: bool,
    pub show_tooltip: bool,
    pub width: i32,
    pub height: i32,
}

impl ItemBody {
    fn to_nbt(&self) -> ProtocolResult<NbtTag> {
        dialog_width(self.width, "dialog item body width")?;
        dialog_width(self.height, "dialog item body height")?;
        let mut fields = BTreeMap::new();
        put(&mut fields, "type", s("minecraft:item"));
        put(&mut fields, "item", self.item.clone());
        if let Some(desc) = &self.description {
            put(&mut fields, "description", desc.to_nbt()?);
        }
        put(&mut fields, "show_decorations", b(self.show_decorations));
        put(&mut fields, "show_tooltip", b(self.show_tooltip));
        put(&mut fields, "width", n(self.width));
        put(&mut fields, "height", n(self.height));
        Ok(compound(fields))
    }
}

/// Unified MC 26.3 dialog body element (`minecraft:plain_message` | `minecraft:item`).
#[derive(Debug, Clone, PartialEq)]
pub enum DialogBody {
    PlainMessage(PlainMessage),
    Item(ItemBody),
}

impl DialogBody {
    fn to_nbt(&self) -> ProtocolResult<NbtTag> {
        match self {
            Self::PlainMessage(m) => m.to_nbt(),
            Self::Item(i) => i.to_nbt(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MultilineOptions {
    pub max_lines: Option<i32>,
    pub height: Option<i32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextInput {
    pub key: String,
    pub label: NbtTag,
    pub label_visible: bool,
    pub width: i32,
    pub initial: String,
    pub max_length: i32,
    pub multiline: Option<MultilineOptions>,
}

impl TextInput {
    fn to_nbt(&self) -> ProtocolResult<NbtTag> {
        dialog_width(self.width, "dialog text input width")?;
        positive(self.max_length, "dialog text input max_length")?;
        if self.key.is_empty() || self.key.encode_utf16().count() > MAX_UTF16 {
            return Err(err("invalid dialog input key"));
        }
        if self.initial.encode_utf16().count() > self.max_length as usize {
            return Err(err("dialog initial text exceeds max_length"));
        }
        let mut fields = BTreeMap::new();
        put(&mut fields, "type", s("minecraft:text"));
        put(&mut fields, "key", s(&self.key));
        put(&mut fields, "label", self.label.clone());
        put(&mut fields, "label_visible", b(self.label_visible));
        put(&mut fields, "width", n(self.width));
        put(&mut fields, "initial", s(&self.initial));
        put(&mut fields, "max_length", n(self.max_length));
        if let Some(m) = self.multiline {
            let mut mf = BTreeMap::new();
            if let Some(lines) = m.max_lines {
                positive(lines, "dialog text input max_lines")?;
                put(&mut mf, "max_lines", n(lines));
            }
            if let Some(height) = m.height {
                dialog_width(height, "dialog text input height")?;
                put(&mut mf, "height", n(height));
            }
            put(&mut fields, "multiline", compound(mf));
        }
        Ok(compound(fields))
    }
}

/// MC 26.3 `BooleanInput` (`minecraft:boolean`).
#[derive(Debug, Clone, PartialEq)]
pub struct BooleanInput {
    pub key: String,
    pub label: NbtTag,
    pub initial: bool,
    pub on_true: String,
    pub on_false: String,
}

impl BooleanInput {
    fn to_nbt(&self) -> ProtocolResult<NbtTag> {
        if self.key.is_empty() || self.key.encode_utf16().count() > MAX_UTF16 {
            return Err(err("invalid dialog boolean input key"));
        }
        Ok(compound([
            ("type".into(), s("minecraft:boolean")),
            ("key".into(), s(&self.key)),
            ("label".into(), self.label.clone()),
            ("initial".into(), b(self.initial)),
            ("on_true".into(), s(&self.on_true)),
            ("on_false".into(), s(&self.on_false)),
        ]))
    }
}

/// Single option entry for MC 26.3 `SingleOptionInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct SingleOptionEntry {
    pub id: String,
    pub display: Option<NbtTag>,
    pub initial: bool,
}

/// MC 26.3 `SingleOptionInput` (`minecraft:single_option`).
#[derive(Debug, Clone, PartialEq)]
pub struct SingleOptionInput {
    pub key: String,
    pub label: NbtTag,
    pub label_visible: bool,
    pub width: i32,
    pub options: Vec<SingleOptionEntry>,
}

impl SingleOptionInput {
    fn to_nbt(&self) -> ProtocolResult<NbtTag> {
        dialog_width(self.width, "dialog single_option width")?;
        if self.key.is_empty() || self.key.encode_utf16().count() > MAX_UTF16 {
            return Err(err("invalid dialog single_option input key"));
        }
        if self.options.is_empty() || self.options.len() > 1024 {
            return Err(err("invalid dialog single_option entries"));
        }
        let mut opt_tags = Vec::with_capacity(self.options.len());
        for opt in &self.options {
            let mut of = BTreeMap::new();
            put(&mut of, "id", s(&opt.id));
            if let Some(disp) = &opt.display {
                put(&mut of, "display", disp.clone());
            }
            if opt.initial {
                put(&mut of, "initial", b(true));
            }
            opt_tags.push(compound(of));
        }
        Ok(compound([
            ("type".into(), s("minecraft:single_option")),
            ("key".into(), s(&self.key)),
            ("label".into(), self.label.clone()),
            ("label_visible".into(), b(self.label_visible)),
            ("width".into(), n(self.width)),
            ("options".into(), NbtTag::List(opt_tags)),
        ]))
    }
}

/// MC 26.3 `NumberRangeInput` (`minecraft:number_range`).
#[derive(Debug, Clone, PartialEq)]
pub struct NumberRangeInput {
    pub key: String,
    pub label: NbtTag,
    pub label_format: Option<String>,
    pub width: i32,
    pub start: f32,
    pub end: f32,
    pub initial: f32,
    pub step: Option<f32>,
}

impl NumberRangeInput {
    fn to_nbt(&self) -> ProtocolResult<NbtTag> {
        dialog_width(self.width, "dialog number_range width")?;
        if self.key.is_empty() || self.key.encode_utf16().count() > MAX_UTF16 {
            return Err(err("invalid dialog number_range input key"));
        }
        if !self.start.is_finite()
            || !self.end.is_finite()
            || !self.initial.is_finite()
            || self.start >= self.end
            || self.initial < self.start
            || self.initial > self.end
            || self.step.is_some_and(|st| !st.is_finite() || st <= 0.0)
        {
            return Err(err("invalid dialog number_range bounds"));
        }
        let mut fields = BTreeMap::new();
        put(&mut fields, "type", s("minecraft:number_range"));
        put(&mut fields, "key", s(&self.key));
        put(&mut fields, "label", self.label.clone());
        if let Some(fmt) = &self.label_format {
            put(&mut fields, "label_format", s(fmt));
        }
        put(&mut fields, "width", n(self.width));
        put(&mut fields, "start", NbtTag::Float(self.start));
        put(&mut fields, "end", NbtTag::Float(self.end));
        put(&mut fields, "initial", NbtTag::Float(self.initial));
        if let Some(step) = self.step {
            put(&mut fields, "step", NbtTag::Float(step));
        }
        Ok(compound(fields))
    }
}

/// Unified MC 26.3 dialog input (`text` | `boolean` | `single_option` | `number_range`).
#[derive(Debug, Clone, PartialEq)]
pub enum DialogInput {
    Text(TextInput),
    Boolean(BooleanInput),
    SingleOption(SingleOptionInput),
    NumberRange(NumberRangeInput),
}

impl DialogInput {
    pub fn key(&self) -> &str {
        match self {
            Self::Text(v) => &v.key,
            Self::Boolean(v) => &v.key,
            Self::SingleOption(v) => &v.key,
            Self::NumberRange(v) => &v.key,
        }
    }

    fn to_nbt(&self) -> ProtocolResult<NbtTag> {
        match self {
            Self::Text(v) => v.to_nbt(),
            Self::Boolean(v) => v.to_nbt(),
            Self::SingleOption(v) => v.to_nbt(),
            Self::NumberRange(v) => v.to_nbt(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DialogBase {
    pub title: NbtTag,
    pub external_title: Option<NbtTag>,
    pub can_close_with_escape: bool,
    pub pause: bool,
    pub after_action: AfterAction,
    pub body: Vec<DialogBody>,
    pub inputs: Vec<DialogInput>,
}

impl DialogBase {
    fn fields(&self) -> ProtocolResult<BTreeMap<String, NbtTag>> {
        // Verified against 26.3 CommonDialogData.MAP_CODEC validator:
        // pausing dialogs must use an after_action that unpauses the game.
        if self.pause && !self.after_action.will_unpause() {
            return Err(err(
                "dialogs that pause must use after_action=close or wait_for_response",
            ));
        }
        bounded(self.body.len(), 4096)?;
        bounded(self.inputs.len(), 4096)?;
        let mut fields = BTreeMap::new();
        put(&mut fields, "title", self.title.clone());
        if let Some(t) = &self.external_title {
            put(&mut fields, "external_title", t.clone());
        }
        put(
            &mut fields,
            "can_close_with_escape",
            b(self.can_close_with_escape),
        );
        put(&mut fields, "pause", b(self.pause));
        put(&mut fields, "after_action", s(self.after_action.key()));
        if !self.body.is_empty() {
            let list = self
                .body
                .iter()
                .map(DialogBody::to_nbt)
                .collect::<ProtocolResult<Vec<_>>>()?;
            put(&mut fields, "body", NbtTag::List(list));
        }
        if !self.inputs.is_empty() {
            let mut keys = BTreeSet::new();
            let mut list = Vec::with_capacity(self.inputs.len());
            for input in &self.inputs {
                if !keys.insert(input.key()) {
                    return Err(err("duplicate dialog input key"));
                }
                list.push(input.to_nbt()?);
            }
            put(&mut fields, "inputs", NbtTag::List(list));
        }
        Ok(fields)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Static custom click event (`StaticAction` wrapping `ClickEvent$Custom`).
    Custom {
        id: String,
        payload: Option<NbtTag>,
    },
    /// Dynamic custom action (`CustomAll`, `minecraft:dynamic/custom`): client collects
    /// dialog inputs and merges `additions`.
    DynamicCustom {
        id: String,
        additions: BTreeMap<String, NbtTag>,
    },
    OpenUrl {
        url: String,
    },
    RunCommand {
        command: String,
    },
    CopyToClipboard {
        value: String,
    },
}

impl Action {
    fn to_nbt(&self) -> ProtocolResult<NbtTag> {
        let mut fields = BTreeMap::new();
        match self {
            Self::Custom { id, payload } => {
                validate_id(id)?;
                put(&mut fields, "type", s("minecraft:custom"));
                put(&mut fields, "id", s(id));
                if let Some(p) = payload {
                    put(&mut fields, "payload", p.clone());
                }
            }
            Self::DynamicCustom { id, additions } => {
                validate_id(id)?;
                put(&mut fields, "type", s("minecraft:dynamic/custom"));
                put(&mut fields, "id", s(id));
                if !additions.is_empty() {
                    put(&mut fields, "additions", compound(additions.clone()));
                }
            }
            Self::OpenUrl { url } => {
                if !(url.starts_with("https://") || url.starts_with("http://"))
                    || url.chars().any(|c| c.is_control() || c.is_whitespace())
                {
                    return Err(err("unsupported dialog URL"));
                }
                put(&mut fields, "type", s("minecraft:open_url"));
                put(&mut fields, "url", s(url));
            }
            Self::RunCommand { command } => {
                if command.trim().is_empty() || command.chars().any(char::is_control) {
                    return Err(err("invalid dialog run_command"));
                }
                put(&mut fields, "type", s("minecraft:run_command"));
                put(&mut fields, "command", s(command));
            }
            Self::CopyToClipboard { value } => {
                if value.encode_utf16().count() > MAX_UTF16 || value.contains('\0') {
                    return Err(err("invalid dialog copy_to_clipboard"));
                }
                put(&mut fields, "type", s("minecraft:copy_to_clipboard"));
                put(&mut fields, "value", s(value));
            }
        }
        Ok(compound(fields))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActionButton {
    pub label: NbtTag,
    pub tooltip: Option<NbtTag>,
    pub width: i32,
    pub action: Option<Action>,
}

impl ActionButton {
    fn to_nbt(&self) -> ProtocolResult<NbtTag> {
        dialog_width(self.width, "dialog button width")?;
        let mut fields = BTreeMap::new();
        put(&mut fields, "label", self.label.clone());
        put(&mut fields, "width", n(self.width));
        if let Some(t) = &self.tooltip {
            put(&mut fields, "tooltip", t.clone());
        }
        if let Some(action) = &self.action {
            put(&mut fields, "action", action.to_nbt()?);
        }
        Ok(compound(fields))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DialogKind {
    Notice {
        action: ActionButton,
    },
    MultiAction {
        actions: Vec<ActionButton>,
        exit_action: Option<ActionButton>,
        columns: i32,
    },
    Confirmation {
        yes: ActionButton,
        no: ActionButton,
    },
    DialogList {
        dialogs: Vec<String>,
        exit_action: Option<ActionButton>,
        columns: i32,
        button_width: i32,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Dialog {
    pub base: DialogBase,
    pub kind: DialogKind,
}

impl Dialog {
    pub fn to_network_nbt(&self) -> ProtocolResult<NbtTag> {
        let mut fields = self.base.fields()?;
        match &self.kind {
            DialogKind::Notice { action } => {
                put(&mut fields, "type", s("minecraft:notice"));
                put(&mut fields, "action", action.to_nbt()?);
            }
            DialogKind::MultiAction {
                actions,
                exit_action,
                columns,
            } => {
                positive(*columns, "multi_action columns")?;
                if actions.is_empty() {
                    return Err(err("multi_action requires at least one action"));
                }
                bounded(actions.len(), 4096)?;
                put(&mut fields, "type", s("minecraft:multi_action"));
                put(&mut fields, "columns", n(*columns));
                let list = actions
                    .iter()
                    .map(ActionButton::to_nbt)
                    .collect::<ProtocolResult<Vec<_>>>()?;
                put(&mut fields, "actions", NbtTag::List(list));
                if let Some(a) = exit_action {
                    put(&mut fields, "exit_action", a.to_nbt()?);
                }
            }
            DialogKind::Confirmation { yes, no } => {
                put(&mut fields, "type", s("minecraft:confirmation"));
                put(&mut fields, "yes", yes.to_nbt()?);
                put(&mut fields, "no", no.to_nbt()?);
            }
            DialogKind::DialogList {
                dialogs,
                exit_action,
                columns,
                button_width,
            } => {
                positive(*columns, "dialog_list columns")?;
                dialog_width(*button_width, "dialog_list button_width")?;
                if dialogs.is_empty() {
                    return Err(err("dialog_list requires at least one dialog key"));
                }
                bounded(dialogs.len(), 4096)?;
                let mut entries = Vec::with_capacity(dialogs.len());
                for d in dialogs {
                    validate_id(d)?;
                    entries.push(s(d));
                }
                put(&mut fields, "type", s("minecraft:dialog_list"));
                put(&mut fields, "dialogs", NbtTag::List(entries));
                put(&mut fields, "columns", n(*columns));
                put(&mut fields, "button_width", n(*button_width));
                if let Some(a) = exit_action {
                    put(&mut fields, "exit_action", a.to_nbt()?);
                }
            }
        }
        Ok(compound(fields))
    }
}

fn validate_inline_dialog_tag(inline: &NbtTag) -> ProtocolResult<()> {
    let NbtTag::Compound(fields) = inline else {
        return Err(err("dialog is not compound"));
    };
    match fields.get("type") {
        Some(NbtTag::String(t))
            if matches!(
                t.as_str(),
                "minecraft:notice"
                    | "notice"
                    | "minecraft:multi_action"
                    | "multi_action"
                    | "minecraft:confirmation"
                    | "confirmation"
                    | "minecraft:dialog_list"
                    | "dialog_list"
                    | "minecraft:server_links"
                    | "server_links"
            ) =>
        {
            Ok(())
        }
        _ => Err(err("unsupported dialog type")),
    }
}

/// Holder payload for Play `ShowDialog` (`Dialog.STREAM_CODEC` = `ByteBufCodecs.holder`).
#[derive(Debug, Clone, PartialEq)]
pub enum DialogHolder {
    /// Inline direct dialog definition (`VarInt(0)` + Network NBT).
    Inline(NbtTag),
    /// Registry-referenced dialog ID (`VarInt(id + 1)`).
    Registry(i32),
}

/// S2C `play/clientbound/minecraft:show_dialog` (ID 143).
///
/// Verified against 26.3 `ClientboundShowDialogPacket.STREAM_CODEC` (`Dialog.STREAM_CODEC`).
#[derive(Debug, Clone, PartialEq)]
pub struct ShowDialog {
    holder: DialogHolder,
}

impl ShowDialog {
    pub fn new(dialog: &Dialog) -> ProtocolResult<Self> {
        Ok(Self {
            holder: DialogHolder::Inline(dialog.to_network_nbt()?),
        })
    }

    pub fn from_registry_id(id: i32) -> ProtocolResult<Self> {
        nonnegative(id, "dialog registry ID")?;
        Ok(Self {
            holder: DialogHolder::Registry(id),
        })
    }

    pub fn holder(&self) -> &DialogHolder {
        &self.holder
    }

    pub fn inline(&self) -> Option<&NbtTag> {
        match &self.holder {
            DialogHolder::Inline(tag) => Some(tag),
            DialogHolder::Registry(_) => None,
        }
    }

    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let raw = r.read_varint()?;
        if raw < 0 {
            return Err(bad("dialog holder", raw));
        }
        if raw == 0 {
            let inline = nbt(r)?;
            validate_inline_dialog_tag(&inline)?;
            Ok(Self {
                holder: DialogHolder::Inline(inline),
            })
        } else {
            Ok(Self {
                holder: DialogHolder::Registry(raw - 1),
            })
        }
    }
}

impl ClientboundPacket for ShowDialog {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::SHOW_DIALOG;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        match &self.holder {
            DialogHolder::Inline(inline) => {
                w.write_varint(0);
                put_nbt(&mut w, inline)
            }
            DialogHolder::Registry(id) => {
                let encoded = nonnegative(*id, "dialog registry ID")?
                    .checked_add(1)
                    .ok_or_else(|| bad("dialog holder overflow", *id))?;
                w.write_varint(encoded);
                Ok(())
            }
        }
    }
}

/// S2C `configuration/clientbound/minecraft:show_dialog` (ID 19).
///
/// Verified against 26.3 `ClientboundShowDialogPacket.CONTEXT_FREE_STREAM_CODEC`:
/// encodes `Dialog.CONTEXT_FREE_STREAM_CODEC` (direct anonymous Network NBT, **no** VarInt holder prefix).
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigShowDialog {
    inline: NbtTag,
}

impl ConfigShowDialog {
    pub fn new(dialog: &Dialog) -> ProtocolResult<Self> {
        Ok(Self {
            inline: dialog.to_network_nbt()?,
        })
    }

    pub fn inline(&self) -> &NbtTag {
        &self.inline
    }

    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        let inline = nbt(r)?;
        validate_inline_dialog_tag(&inline)?;
        end(r, Self::PACKET_ID)?;
        Ok(Self { inline })
    }
}

impl ClientboundPacket for ConfigShowDialog {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::SHOW_DIALOG;

    fn encode(&self, buf: &mut BytesMut) -> ProtocolResult<()> {
        let mut w = PacketWriter::new(buf);
        put_nbt(&mut w, &self.inline)
    }
}

/// S2C `play/clientbound/minecraft:clear_dialog` (ID 142).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClearDialog;

impl ClearDialog {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        end(r, Self::PACKET_ID)?;
        Ok(Self)
    }
}

impl ClientboundPacket for ClearDialog {
    const STATE: ProtocolState = ProtocolState::Play;
    const PACKET_ID: i32 = play::clientbound::CLEAR_DIALOG;

    fn encode(&self, _buf: &mut BytesMut) -> ProtocolResult<()> {
        Ok(())
    }
}

/// S2C `configuration/clientbound/minecraft:clear_dialog` (ID 18).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConfigClearDialog;

impl ConfigClearDialog {
    pub fn decode_body(r: &mut PacketReader<'_>) -> ProtocolResult<Self> {
        end(r, Self::PACKET_ID)?;
        Ok(Self)
    }
}

impl ClientboundPacket for ConfigClearDialog {
    const STATE: ProtocolState = ProtocolState::Configuration;
    const PACKET_ID: i32 = configuration::clientbound::CLEAR_DIALOG;

    fn encode(&self, _buf: &mut BytesMut) -> ProtocolResult<()> {
        Ok(())
    }
}

/// Extracts top-level `NbtTag::String` entries from a `CustomClickAction.payload` compound
/// (produced by `CustomAll.createAction` when a player submits a dialog).
///
/// Caller must allowlist expected input keys, enforce configured max lengths, and verify
/// the custom action ID and owning dialog session.
pub fn extract_text_inputs(payload: Option<&NbtTag>) -> ProtocolResult<BTreeMap<String, String>> {
    let Some(payload) = payload else {
        return Ok(BTreeMap::new());
    };
    let NbtTag::Compound(fields) = payload else {
        return Err(err("dialog action payload is not compound"));
    };
    bounded(fields.len(), 4096)?;
    let mut out = BTreeMap::new();
    for (key, value) in fields.entries() {
        if let NbtTag::String(text) = value {
            if key.is_empty()
                || key.encode_utf16().count() > MAX_UTF16
                || text.encode_utf16().count() > MAX_UTF16
            {
                return Err(err("dialog text key/value exceeds limit"));
            }
            out.insert(key.clone(), text.clone());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> DialogBase {
        DialogBase {
            title: s("Welcome"),
            external_title: None,
            can_close_with_escape: true,
            pause: false,
            after_action: AfterAction::Close,
            body: vec![DialogBody::PlainMessage(PlainMessage {
                contents: s("Hello"),
                width: 200,
            })],
            inputs: vec![DialogInput::Text(TextInput {
                key: "name".into(),
                label: s("Name"),
                label_visible: true,
                width: 180,
                initial: "test".into(),
                max_length: 20,
                multiline: None,
            })],
        }
    }

    fn button(label: &str, action: Option<Action>) -> ActionButton {
        ActionButton {
            label: s(label),
            tooltip: None,
            width: 150,
            action,
        }
    }

    fn roundtrip(kind: DialogKind) {
        let dialog = Dialog { base: base(), kind };
        let p = ShowDialog::new(&dialog).unwrap();
        let mut a = BytesMut::new();
        p.encode(&mut a).unwrap();
        assert_eq!(a[0], 0);
        let mut r = PacketReader::new(&a);
        let q = ShowDialog::decode_body(&mut r).unwrap();
        end(&mut r, ShowDialog::PACKET_ID).unwrap();
        assert_eq!(p, q);

        // Configuration context-free variant has NO leading VarInt(0).
        let cp = ConfigShowDialog::new(&dialog).unwrap();
        let mut ca = BytesMut::new();
        cp.encode(&mut ca).unwrap();
        assert_eq!(ca[0], 0x0A); // TAG_Compound directly
        let mut cr = PacketReader::new(&ca);
        let cq = ConfigShowDialog::decode_body(&mut cr).unwrap();
        end(&mut cr, ConfigShowDialog::PACKET_ID).unwrap();
        assert_eq!(cp, cq);
    }

    #[test]
    fn s4i_config_dialog_and_post_effects_codec_parity_263() {
        use crate::packets::config::CustomClickAction;
        use crate::packets::config_ext::ClientboundPostEffects;
        use crate::types::Identifier;
        let dialog = Dialog {
            base: base(),
            kind: DialogKind::Notice {
                action: button(
                    "OK",
                    Some(Action::Custom {
                        id: "arrow:done".into(),
                        payload: Some(NbtTag::String("nonce".into())),
                    }),
                ),
            },
        };
        let shown = ConfigShowDialog::new(&dialog).unwrap();
        let mut bytes = BytesMut::new();
        shown.encode(&mut bytes).unwrap();
        assert_eq!(bytes[0], 0x0a); // direct compound, not a Play holder ID
        let native = NbtTag::decode_network(&mut PacketReader::new(&bytes)).unwrap();
        assert_eq!(&native, shown.inline());
        let decoded = ConfigShowDialog::decode_body(&mut PacketReader::new(&bytes)).unwrap();
        assert_eq!(shown, decoded);
        bytes.extend_from_slice(&[0]);
        assert!(ConfigShowDialog::decode_body(&mut PacketReader::new(&bytes)).is_err());
        assert!(ConfigClearDialog::decode_body(&mut PacketReader::new(&[])).is_ok());
        assert!(ConfigClearDialog::decode_body(&mut PacketReader::new(&[0])).is_err());

        // This is a packet-codec witness, not a claim these IDs render effects.
        let effects = ClientboundPostEffects {
            post_effects: vec![
                Identifier::parse("minecraft:blur").unwrap(),
                Identifier::parse("arrow:other").unwrap(),
            ],
        };
        bytes.clear();
        effects.encode(&mut bytes).unwrap();
        assert_eq!(&bytes[..], b"\x02\x0eminecraft:blur\x0barrow:other");
        assert_eq!(
            ClientboundPostEffects::decode_body(&mut PacketReader::new(&bytes))
                .unwrap()
                .post_effects,
            effects.post_effects
        );
        bytes.extend_from_slice(&[0]);
        assert!(ClientboundPostEffects::decode_body(&mut PacketReader::new(&bytes)).is_err());

        // Actual length-prefixed optional NBT: None is one byte TAG_END.
        let click = CustomClickAction {
            id: Identifier::parse("arrow:done").unwrap(),
            payload: None,
        };
        bytes.clear();
        click.encode(&mut bytes).unwrap();
        assert_eq!(&bytes[..], b"\x0aarrow:done\x01\x00");
        let mut r = PacketReader::new(&bytes);
        assert_eq!(CustomClickAction::decode_body(&mut r).unwrap(), click);
        assert!(r.is_empty());
        let with_data = CustomClickAction {
            id: click.id,
            payload: Some(NbtTag::String("nonce".into())),
        };
        bytes.clear();
        with_data.encode(&mut bytes).unwrap();
        assert_eq!(&bytes[..], b"\x0aarrow:done\x08\x08\x00\x05nonce");
        assert_eq!(
            CustomClickAction::decode_body(&mut PacketReader::new(&bytes)).unwrap(),
            with_data
        );
        let excessive = CustomClickAction {
            id: with_data.id,
            payload: Some(NbtTag::ByteArray(vec![
                0;
                CustomClickAction::MAX_PAYLOAD_BYTES
            ])),
        };
        bytes.clear();
        bytes.extend_from_slice(&[0x7f]);
        assert!(excessive.encode(&mut bytes).is_err());
        assert_eq!(
            &bytes[..],
            &[0x7f],
            "failed encoding must not expose a partial packet"
        );
    }

    #[test]
    fn show_dialog_round_trip() {
        roundtrip(DialogKind::Notice {
            action: button("OK", None),
        });
        roundtrip(DialogKind::MultiAction {
            actions: vec![
                button(
                    "Submit",
                    Some(Action::DynamicCustom {
                        id: "arrow:submit".into(),
                        additions: BTreeMap::new(),
                    }),
                ),
                button(
                    "More",
                    Some(Action::OpenUrl {
                        url: "https://example.invalid/".into(),
                    }),
                ),
            ],
            exit_action: Some(button("Exit", None)),
            columns: 2,
        });
        roundtrip(DialogKind::Confirmation {
            yes: button(
                "Yes",
                Some(Action::Custom {
                    id: "arrow:confirm".into(),
                    payload: None,
                }),
            ),
            no: button("No", None),
        });

        // Registry holder reference in Play ShowDialog
        let reg = ShowDialog::from_registry_id(5).unwrap();
        let mut buf = BytesMut::new();
        reg.encode(&mut buf).unwrap();
        assert_eq!(&buf[..], &[6]);
        assert_eq!(
            ShowDialog::decode_body(&mut PacketReader::new(&buf)).unwrap(),
            reg
        );
    }

    #[test]
    fn enforces_26_3_width_and_pause_invariants() {
        let mut b = base();
        b.pause = true;
        b.after_action = AfterAction::None;
        let bad_pause = Dialog {
            base: b,
            kind: DialogKind::Notice {
                action: button("OK", None),
            },
        };
        assert!(ShowDialog::new(&bad_pause).is_err());

        let bad_width = Dialog {
            base: base(),
            kind: DialogKind::Notice {
                action: ActionButton {
                    label: s("Too wide"),
                    tooltip: None,
                    width: 1025,
                    action: None,
                },
            },
        };
        assert!(ShowDialog::new(&bad_width).is_err());
    }

    #[test]
    fn clear_dialog_round_trip() {
        let mut a = BytesMut::new();
        ClearDialog.encode(&mut a).unwrap();
        assert!(a.is_empty());
        assert_eq!(
            ClearDialog::decode_body(&mut PacketReader::new(&a)).unwrap(),
            ClearDialog
        );
        ConfigClearDialog.encode(&mut a).unwrap();
        assert!(a.is_empty());
        assert_eq!(
            ConfigClearDialog::decode_body(&mut PacketReader::new(&a)).unwrap(),
            ConfigClearDialog
        );
    }

    #[test]
    fn text_input_extraction() {
        let p = compound([("name".into(), s("alice")), ("revision".into(), n(7))]);
        assert_eq!(
            extract_text_inputs(Some(&p)).unwrap(),
            BTreeMap::from([("name".into(), "alice".into())])
        );
        assert!(extract_text_inputs(Some(&n(7))).is_err());
        assert!(extract_text_inputs(None).unwrap().is_empty());
    }
}
