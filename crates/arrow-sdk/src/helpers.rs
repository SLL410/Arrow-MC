#![forbid(unsafe_code)]

use crate::types::{ChatText, Location, PlayerRef};
use std::collections::{BTreeMap, BTreeSet};

pub type PlayerUuid = [u8; 16];
const MAX_SESSION_KEYS: usize = 65_536;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionKey {
    pub uuid: PlayerUuid,
    pub generation: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopedError {
    UnavailableIdentity,
    InvalidGeneration,
    StaleGeneration,
    ClosedSession,
    Capacity,
}
pub type PlayerKeyAdapter = fn(&PlayerRef) -> Result<SessionKey, ScopedError>;

#[derive(Clone, Copy)]
struct Watermark {
    generation: u64,
    closed: bool,
}

pub struct PlayerScoped<T> {
    entries: BTreeMap<PlayerUuid, (u64, T)>,
    watermark: BTreeMap<PlayerUuid, Watermark>,
    identity: PlayerKeyAdapter,
    max_tracked: usize,
}
impl<T> PlayerScoped<T> {
    pub fn new(identity: PlayerKeyAdapter) -> Self {
        Self {
            entries: BTreeMap::new(),
            watermark: BTreeMap::new(),
            identity,
            max_tracked: MAX_SESSION_KEYS,
        }
    }
    pub fn with_limit(identity: PlayerKeyAdapter, max_tracked: usize) -> Result<Self, ScopedError> {
        if max_tracked == 0 || max_tracked > MAX_SESSION_KEYS {
            return Err(ScopedError::Capacity);
        }
        Ok(Self {
            max_tracked,
            ..Self::new(identity)
        })
    }
    fn key(&self, player: &PlayerRef) -> Result<SessionKey, ScopedError> {
        let key = (self.identity)(player)?;
        if key.generation == 0 {
            return Err(ScopedError::InvalidGeneration);
        }
        Ok(key)
    }
    fn observe_key(&mut self, key: SessionKey) -> Result<(), ScopedError> {
        if key.generation == 0 {
            return Err(ScopedError::InvalidGeneration);
        }
        if let Some(w) = self.watermark.get(&key.uuid) {
            if key.generation < w.generation {
                return Err(ScopedError::StaleGeneration);
            }
            if key.generation == w.generation {
                return if w.closed {
                    Err(ScopedError::ClosedSession)
                } else {
                    Ok(())
                };
            }
        } else if self.watermark.len() >= self.max_tracked {
            // Never evict a tombstone: a delayed older event could resurrect it.
            return Err(ScopedError::Capacity);
        }
        drop(self.entries.remove(&key.uuid));
        *self.watermark.entry(key.uuid).or_insert(Watermark {
            generation: key.generation,
            closed: false,
        }) = Watermark {
            generation: key.generation,
            closed: false,
        };
        Ok(())
    }
    // Call on the verified join event, before using even immutable getters.
    pub fn observe_online(&mut self, player: PlayerRef) -> Result<(), ScopedError> {
        let key = self.key(&player)?;
        self.observe_key(key)
    }
    fn get_key(&self, key: SessionKey) -> Option<&T> {
        let mark = self.watermark.get(&key.uuid)?;
        if mark.closed || mark.generation != key.generation {
            return None;
        }
        let (generation, value) = self.entries.get(&key.uuid)?;
        if *generation == key.generation {
            Some(value)
        } else {
            None
        }
    }
    pub fn get(&self, player: PlayerRef) -> Result<Option<&T>, ScopedError> {
        Ok(self.get_key(self.key(&player)?))
    }
    fn get_mut_key(&mut self, key: SessionKey) -> Result<Option<&mut T>, ScopedError> {
        self.observe_key(key)?;
        Ok(self.entries.get_mut(&key.uuid).map(|(_, value)| value))
    }
    pub fn get_mut(&mut self, player: PlayerRef) -> Result<Option<&mut T>, ScopedError> {
        let key = self.key(&player)?;
        self.get_mut_key(key)
    }
    fn insert_key(&mut self, key: SessionKey, value: T) -> Result<Option<T>, ScopedError> {
        self.observe_key(key)?;
        Ok(self
            .entries
            .insert(key.uuid, (key.generation, value))
            .map(|(_, old)| old))
    }
    pub fn insert(&mut self, player: PlayerRef, value: T) -> Result<Option<T>, ScopedError> {
        let key = self.key(&player)?;
        self.insert_key(key, value)
    }
    fn get_or_insert_key(
        &mut self,
        key: SessionKey,
        init: impl FnOnce() -> T,
    ) -> Result<&mut T, ScopedError> {
        self.observe_key(key)?;
        Ok(&mut self
            .entries
            .entry(key.uuid)
            .or_insert_with(|| (key.generation, init()))
            .1)
    }
    pub fn get_or_insert_with(
        &mut self,
        player: PlayerRef,
        init: impl FnOnce() -> T,
    ) -> Result<&mut T, ScopedError> {
        let key = self.key(&player)?;
        self.get_or_insert_key(key, init)
    }
    fn remove_key(&mut self, key: SessionKey) -> Result<Option<T>, ScopedError> {
        self.observe_key(key)?;
        Ok(self.entries.remove(&key.uuid).map(|(_, value)| value))
    }
    pub fn remove(&mut self, player: PlayerRef) -> Result<Option<T>, ScopedError> {
        let key = self.key(&player)?;
        self.remove_key(key)
    }
    pub fn retain_online(&mut self, mut is_online: impl FnMut(SessionKey) -> bool) {
        let marks = &mut self.watermark;
        // Revoke even observed sessions that have no stored value yet.
        for (&uuid, mark) in marks.iter_mut() {
            if !mark.closed
                && !is_online(SessionKey {
                    uuid,
                    generation: mark.generation,
                })
            {
                mark.closed = true;
            }
        }
        self.entries.retain(|uuid, (generation, _)| {
            marks
                .get(uuid)
                .is_some_and(|w| !w.closed && w.generation == *generation)
        });
    }
    // Administrative revoke of the current observed UUID, not a stale quit API.
    pub fn clear_session(&mut self, uuid: PlayerUuid) -> Option<T> {
        if let Some(w) = self.watermark.get_mut(&uuid) {
            w.closed = true;
        }
        self.entries.remove(&uuid).map(|(_, value)| value)
    }
    fn close_key(&mut self, key: SessionKey) -> Result<Option<T>, ScopedError> {
        if let Some(w) = self.watermark.get(&key.uuid)
            && w.generation == key.generation
            && w.closed
        {
            return Ok(None);
        }
        self.observe_key(key)?;
        Ok(self.clear_session(key.uuid))
    }
    pub fn clear_session_for(&mut self, player: PlayerRef) -> Result<Option<T>, ScopedError> {
        let key = self.key(&player)?;
        self.close_key(key)
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CooldownError {
    Remaining(u64),
    ClockRegression { previous: u64, supplied: u64 },
}
// Compatibility interface reserves this fail-closed value on invalid clock.
// Use checked methods to distinguish it from a legitimate u64::MAX duration.
pub const COOLDOWN_INVALID_CLOCK: u64 = u64::MAX;
#[derive(Clone, Copy)]
struct Cooldown {
    started: u64,
    duration: u64,
}
impl Cooldown {
    fn remaining(self, now: u64) -> u64 {
        match now.checked_sub(self.started) {
            Some(elapsed) => self.duration.saturating_sub(elapsed),
            None => self.duration,
        }
    }
}
pub struct CooldownMap<K: Ord> {
    players: BTreeMap<PlayerUuid, BTreeMap<K, Cooldown>>,
    clock: Option<u64>,
}
impl<K: Ord> Default for CooldownMap<K> {
    fn default() -> Self {
        Self {
            players: BTreeMap::new(),
            clock: None,
        }
    }
}
impl<K: Ord> CooldownMap<K> {
    pub fn new() -> Self {
        Self::default()
    }
    fn check_clock(&self, now: u64) -> Result<(), CooldownError> {
        if let Some(previous) = self.clock
            && now < previous
        {
            return Err(CooldownError::ClockRegression {
                previous,
                supplied: now,
            });
        }
        Ok(())
    }
    pub fn remaining_checked(
        &self,
        uuid: PlayerUuid,
        key: &K,
        now: u64,
    ) -> Result<u64, CooldownError> {
        self.check_clock(now)?;
        Ok(self
            .players
            .get(&uuid)
            .and_then(|m| m.get(key))
            .map_or(0, |c| c.remaining(now)))
    }
    pub fn remaining(&self, uuid: PlayerUuid, key: &K, now: u64) -> u64 {
        self.remaining_checked(uuid, key, now)
            .unwrap_or(COOLDOWN_INVALID_CLOCK)
    }
    pub fn try_acquire_checked(
        &mut self,
        uuid: PlayerUuid,
        key: K,
        now: u64,
        duration: u64,
    ) -> Result<(), CooldownError> {
        let remaining = self.remaining_checked(uuid, &key, now)?;
        self.clock = Some(now);
        if remaining > 0 {
            return Err(CooldownError::Remaining(remaining));
        }
        if duration == 0 {
            self.reset(uuid, &key);
        } else {
            *self
                .players
                .entry(uuid)
                .or_default()
                .entry(key)
                .or_insert(Cooldown {
                    started: now,
                    duration,
                }) = Cooldown {
                started: now,
                duration,
            };
        }
        Ok(())
    }
    pub fn try_acquire(
        &mut self,
        uuid: PlayerUuid,
        key: K,
        now: u64,
        duration: u64,
    ) -> Result<(), u64> {
        match self.try_acquire_checked(uuid, key, now, duration) {
            Ok(()) => Ok(()),
            Err(CooldownError::Remaining(n)) => Err(n),
            Err(CooldownError::ClockRegression { .. }) => Err(COOLDOWN_INVALID_CLOCK),
        }
    }
    pub fn reset(&mut self, uuid: PlayerUuid, key: &K) -> bool {
        let Some(keys) = self.players.get_mut(&uuid) else {
            return false;
        };
        let removed = keys.remove(key).is_some();
        if keys.is_empty() {
            drop(self.players.remove(&uuid));
        }
        removed
    }
    pub fn prune_expired(&mut self, now: u64) -> Result<usize, CooldownError> {
        self.check_clock(now)?;
        self.clock = Some(now);
        let mut count = 0usize;
        self.players.retain(|_, keys| {
            let before = keys.len();
            keys.retain(|_, c| c.remaining(now) > 0);
            count += before - keys.len();
            !keys.is_empty()
        });
        Ok(count)
    }
}

const MAX_CHAT_BYTES: usize = 64 * 1024;
const MAX_CHAT_SPANS: usize = 4096;
const MAX_METADATA_BYTES: usize = 4096;
const MAX_STRUCTURED_BYTES: usize = 256 * 1024;
const MAX_LEGACY_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedColor {
    Black,
    DarkBlue,
    DarkGreen,
    DarkAqua,
    DarkRed,
    DarkPurple,
    Gold,
    Gray,
    DarkGray,
    Blue,
    Green,
    Aqua,
    Red,
    LightPurple,
    Yellow,
    White,
    Hex(u32),
}
impl NamedColor {
    fn from_code(c: char) -> Option<Self> {
        match c.to_ascii_lowercase() {
            '0' => Some(Self::Black),
            '1' => Some(Self::DarkBlue),
            '2' => Some(Self::DarkGreen),
            '3' => Some(Self::DarkAqua),
            '4' => Some(Self::DarkRed),
            '5' => Some(Self::DarkPurple),
            '6' => Some(Self::Gold),
            '7' => Some(Self::Gray),
            '8' => Some(Self::DarkGray),
            '9' => Some(Self::Blue),
            'a' => Some(Self::Green),
            'b' => Some(Self::Aqua),
            'c' => Some(Self::Red),
            'd' => Some(Self::LightPurple),
            'e' => Some(Self::Yellow),
            'f' => Some(Self::White),
            _ => None,
        }
    }
    fn legacy_code(self) -> Option<char> {
        match self {
            Self::Black => Some('0'),
            Self::DarkBlue => Some('1'),
            Self::DarkGreen => Some('2'),
            Self::DarkAqua => Some('3'),
            Self::DarkRed => Some('4'),
            Self::DarkPurple => Some('5'),
            Self::Gold => Some('6'),
            Self::Gray => Some('7'),
            Self::DarkGray => Some('8'),
            Self::Blue => Some('9'),
            Self::Green => Some('a'),
            Self::Aqua => Some('b'),
            Self::Red => Some('c'),
            Self::LightPurple => Some('d'),
            Self::Yellow => Some('e'),
            Self::White => Some('f'),
            Self::Hex(_) => None,
        }
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ColorChoice {
    #[default]
    Inherit,
    Default,
    Set(NamedColor),
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextStyle {
    pub color: ColorChoice,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underlined: Option<bool>,
    pub strikethrough: Option<bool>,
    pub obfuscated: Option<bool>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResolvedStyle {
    pub color: Option<NamedColor>,
    pub bold: bool,
    pub italic: bool,
    pub underlined: bool,
    pub strikethrough: bool,
    pub obfuscated: bool,
}
impl TextStyle {
    fn reset() -> Self {
        Self {
            color: ColorChoice::Default,
            bold: Some(false),
            italic: Some(false),
            underlined: Some(false),
            strikethrough: Some(false),
            obfuscated: Some(false),
        }
    }
    fn selected_color(color: NamedColor) -> Self {
        Self {
            color: ColorChoice::Set(color),
            ..Self::reset()
        }
    }
    fn over(self, parent: Self) -> Self {
        Self {
            color: if self.color == ColorChoice::Inherit {
                parent.color
            } else {
                self.color
            },
            bold: self.bold.or(parent.bold),
            italic: self.italic.or(parent.italic),
            underlined: self.underlined.or(parent.underlined),
            strikethrough: self.strikethrough.or(parent.strikethrough),
            obfuscated: self.obfuscated.or(parent.obfuscated),
        }
    }
    fn resolve(self) -> ResolvedStyle {
        ResolvedStyle {
            color: match self.color {
                ColorChoice::Inherit | ColorChoice::Default => None,
                ColorChoice::Set(c) => Some(c),
            },
            bold: self.bold.unwrap_or(false),
            italic: self.italic.unwrap_or(false),
            underlined: self.underlined.unwrap_or(false),
            strikethrough: self.strikethrough.unwrap_or(false),
            obfuscated: self.obfuscated.unwrap_or(false),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClickAction {
    OpenUrl(String),
    RunCommand(String),
    SuggestCommand(String),
    CopyToClipboard(String),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoverAction {
    ShowText(String),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextError {
    AbiUnavailable,
    Adapter(String),
    Limit,
    InvalidPrefix,
    InvalidHexColor,
    InvalidMetadata,
    AmbiguousLegacyLiteral,
}
#[derive(Debug, Clone, PartialEq, Eq)]
struct Span {
    text: String,
    style: TextStyle,
    click: Option<ClickAction>,
    hover: Option<HoverAction>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedSpan {
    pub text: String,
    pub style: ResolvedStyle,
    pub click: Option<ClickAction>,
    pub hover: Option<HoverAction>,
}
// Implement in the actual crate only after checking the available ChatText API.
// Inputs are bounded, validated inert structured data, not a command executor.
pub type ChatEncoder = fn(&[RenderedSpan]) -> Result<ChatText, TextError>;

#[derive(Clone, Default)]
pub struct TextComponent {
    spans: Vec<Span>,
    style: TextStyle,
    click: Option<ClickAction>,
    hover: Option<HoverAction>,
    encoder: Option<ChatEncoder>,
}
impl TextComponent {
    pub fn literal(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            spans: vec![Span {
                text,
                style: TextStyle::default(),
                click: None,
                hover: None,
            }],
            ..Self::default()
        }
    }
    pub fn color(mut self, color: NamedColor) -> Self {
        self.style.color = ColorChoice::Set(color);
        self
    }
    pub fn default_color(mut self) -> Self {
        self.style.color = ColorChoice::Default;
        self
    }
    pub fn bold(mut self, value: bool) -> Self {
        self.style.bold = Some(value);
        self
    }
    pub fn italic(mut self, value: bool) -> Self {
        self.style.italic = Some(value);
        self
    }
    pub fn underlined(mut self, value: bool) -> Self {
        self.style.underlined = Some(value);
        self
    }
    pub fn strikethrough(mut self, value: bool) -> Self {
        self.style.strikethrough = Some(value);
        self
    }
    pub fn obfuscated(mut self, value: bool) -> Self {
        self.style.obfuscated = Some(value);
        self
    }
    pub fn click(mut self, action: ClickAction) -> Self {
        self.click = Some(action);
        self
    }
    pub fn hover(mut self, action: HoverAction) -> Self {
        self.hover = Some(action);
        self
    }
    pub fn with_chat_encoder(mut self, encoder: ChatEncoder) -> Self {
        self.encoder = Some(encoder);
        self
    }
    // Flatten the child tree without losing inherited vs explicitly disabled styles.
    pub fn append(mut self, child: Self) -> Self {
        for mut span in child.spans {
            span.style = span.style.over(child.style);
            if span.click.is_none() {
                span.click = child.click.clone();
            }
            if span.hover.is_none() {
                span.hover = child.hover.clone();
            }
            self.spans.push(span);
        }
        self
    }
    pub fn to_plain_text(&self) -> String {
        self.spans.iter().map(|span| span.text.as_str()).collect()
    }
    pub fn rendered_spans(&self) -> Result<Vec<RenderedSpan>, TextError> {
        if self.spans.len() > MAX_CHAT_SPANS {
            return Err(TextError::Limit);
        }
        let mut text_bytes = 0usize;
        let mut total = 0usize;
        let mut out = Vec::with_capacity(self.spans.len());
        for span in &self.spans {
            let style = span.style.over(self.style).resolve();
            if matches!(style.color, Some(NamedColor::Hex(n)) if n > 0xff_ffff) {
                return Err(TextError::InvalidHexColor);
            }
            let click = span.click.as_ref().or(self.click.as_ref());
            let hover = span.hover.as_ref().or(self.hover.as_ref());
            let click_bytes = click.map(validate_click).transpose()?.unwrap_or(0);
            let hover_bytes = hover.map(validate_hover).transpose()?.unwrap_or(0);
            text_bytes = text_bytes
                .checked_add(span.text.len())
                .ok_or(TextError::Limit)?;
            total = total
                .checked_add(span.text.len())
                .and_then(|n| n.checked_add(click_bytes))
                .and_then(|n| n.checked_add(hover_bytes))
                .and_then(|n| n.checked_add(32))
                .ok_or(TextError::Limit)?;
            if text_bytes > MAX_CHAT_BYTES || total > MAX_STRUCTURED_BYTES {
                return Err(TextError::Limit);
            }
            out.push(RenderedSpan {
                text: span.text.clone(),
                style,
                click: click.cloned(),
                hover: hover.cloned(),
            });
        }
        Ok(out)
    }
    pub fn to_chat_text(&self) -> Result<ChatText, TextError> {
        let encode = self.encoder.ok_or(TextError::AbiUnavailable)?;
        self.to_chat_text_with(encode)
    }
    pub fn to_chat_text_with(&self, encode: ChatEncoder) -> Result<ChatText, TextError> {
        encode(&self.rendered_spans()?)
    }
    // Legacy format carries presentation only, not click/hover metadata.
    pub fn to_legacy_section_string(&self) -> Result<String, TextError> {
        let mut out = String::new();
        let mut previous = ResolvedStyle::default();
        for span in self.rendered_spans()? {
            // Legacy formatting has no general escape for a literal section sign.
            // Do not turn malformed/literal codes into new live style instructions.
            if span.text.contains('§') {
                return Err(TextError::AmbiguousLegacyLiteral);
            }
            if span.text.is_empty() {
                continue;
            }
            let next = span.style;
            if previous.color != next.color || removes_format(previous, next) {
                write_color(&mut out, next.color)?;
                previous = ResolvedStyle {
                    color: next.color,
                    ..ResolvedStyle::default()
                };
            }
            for (is_set, was_set, code) in [
                (next.obfuscated, previous.obfuscated, 'k'),
                (next.bold, previous.bold, 'l'),
                (next.strikethrough, previous.strikethrough, 'm'),
                (next.underlined, previous.underlined, 'n'),
                (next.italic, previous.italic, 'o'),
            ] {
                if is_set && !was_set {
                    out.push('§');
                    out.push(code);
                }
            }
            out.push_str(&span.text);
            if out.len() > MAX_LEGACY_BYTES {
                return Err(TextError::Limit);
            }
            previous = next;
        }
        Ok(out)
    }
}
fn removes_format(a: ResolvedStyle, b: ResolvedStyle) -> bool {
    (a.bold && !b.bold)
        || (a.italic && !b.italic)
        || (a.underlined && !b.underlined)
        || (a.strikethrough && !b.strikethrough)
        || (a.obfuscated && !b.obfuscated)
}
fn write_color(out: &mut String, color: Option<NamedColor>) -> Result<(), TextError> {
    match color {
        None => out.push_str("§r"),
        Some(NamedColor::Hex(n)) => {
            if n > 0xff_ffff {
                return Err(TextError::InvalidHexColor);
            }
            out.push_str("§x");
            for c in format!("{n:06x}").chars() {
                out.push('§');
                out.push(c);
            }
        }
        Some(named) => {
            let code = named.legacy_code().ok_or(TextError::InvalidHexColor)?;
            out.push('§');
            out.push(code);
        }
    }
    Ok(())
}
fn validate_click(action: &ClickAction) -> Result<usize, TextError> {
    // No I/O, URL resolution, browser opening, clipboard or command execution.
    let (value, valid) = match action {
        ClickAction::OpenUrl(s) => {
            let tail = s
                .strip_prefix("https://")
                .or_else(|| s.strip_prefix("http://"));
            let syntax = tail.is_some_and(|t| {
                let authority = t.split(['/', '?', '#']).next().unwrap_or("");
                !authority.is_empty()
                    && !authority.contains('@')
                    && !s.chars().any(|c| c.is_control() || c.is_whitespace())
            });
            (s, syntax)
        }
        ClickAction::RunCommand(s) => (
            s,
            s.starts_with('/') && s.len() > 1 && !s.chars().any(char::is_control),
        ),
        ClickAction::SuggestCommand(s) => (s, !s.chars().any(char::is_control)),
        ClickAction::CopyToClipboard(s) => (s, !s.contains('\0')),
    };
    if !valid || value.len() > MAX_METADATA_BYTES {
        return Err(TextError::InvalidMetadata);
    }
    Ok(value.len())
}
fn validate_hover(action: &HoverAction) -> Result<usize, TextError> {
    match action {
        HoverAction::ShowText(s) => {
            if s.len() > MAX_METADATA_BYTES || s.contains('\0') {
                return Err(TextError::InvalidMetadata);
            }
            Ok(s.len())
        }
    }
}
pub struct LegacyTextParser {
    prefix: char,
}
impl LegacyTextParser {
    pub fn new(prefix: char) -> Result<Self, TextError> {
        if prefix != '§' && prefix != '&' {
            return Err(TextError::InvalidPrefix);
        }
        Ok(Self { prefix })
    }
    pub fn parse(&self, input: &str) -> TextComponent {
        // This local pure parser is lossless with respect to malformed literal
        // sequences; use parse_checked before accepting unbounded external input.
        let chars: Vec<char> = input.chars().collect();
        let mut style = TextStyle::default();
        let mut spans = Vec::new();
        let mut text = String::new();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] != self.prefix || i + 1 == chars.len() {
                text.push(chars[i]);
                i += 1;
                continue;
            }
            let code = chars[i + 1].to_ascii_lowercase();
            if code == 'x' {
                let mut end = i + 2;
                let mut digits = 0;
                let mut valid = true;
                let mut hex_value = 0u32;
                while digits < 6 && end + 1 < chars.len() && chars[end] == self.prefix {
                    let ch = chars[end + 1];
                    if ch.is_ascii_hexdigit() {
                        if let Some(n) = ch.to_digit(16) {
                            hex_value = (hex_value << 4) | n;
                        }
                    } else {
                        valid = false;
                    }
                    digits += 1;
                    end += 2;
                }
                if valid && digits == 6 {
                    push_span(&mut spans, &mut text, style);
                    style = TextStyle::selected_color(NamedColor::Hex(hex_value));
                } else {
                    // Do not reinterpret a partial/malformed hex candidate as
                    // independent formatting/color codes.
                    text.extend(chars[i..end].iter().copied());
                }
                i = end;
                continue;
            }
            if let Some(color) = NamedColor::from_code(code) {
                push_span(&mut spans, &mut text, style);
                style = TextStyle::selected_color(color);
                i += 2;
                continue;
            }
            let next = match code {
                'k' => Some(TextStyle {
                    obfuscated: Some(true),
                    ..style
                }),
                'l' => Some(TextStyle {
                    bold: Some(true),
                    ..style
                }),
                'm' => Some(TextStyle {
                    strikethrough: Some(true),
                    ..style
                }),
                'n' => Some(TextStyle {
                    underlined: Some(true),
                    ..style
                }),
                'o' => Some(TextStyle {
                    italic: Some(true),
                    ..style
                }),
                'r' => Some(TextStyle::reset()),
                _ => None,
            };
            if let Some(next) = next {
                push_span(&mut spans, &mut text, style);
                style = next;
            } else {
                text.push(chars[i]);
                text.push(chars[i + 1]);
            }
            i += 2;
        }
        push_span(&mut spans, &mut text, style);
        TextComponent {
            spans,
            ..TextComponent::default()
        }
    }
    pub fn parse_checked(&self, input: &str) -> Result<TextComponent, TextError> {
        if input.len() > MAX_CHAT_BYTES {
            return Err(TextError::Limit);
        }
        let text = self.parse(input);
        drop(text.rendered_spans()?);
        Ok(text)
    }
}
fn push_span(spans: &mut Vec<Span>, text: &mut String, style: TextStyle) {
    if !text.is_empty() {
        spans.push(Span {
            text: std::mem::take(text),
            style,
            click: None,
            hover: None,
        });
    }
}
pub fn parse_legacy_text(input: &str, prefix: char) -> TextComponent {
    if let Ok(parser) = LegacyTextParser::new(prefix) {
        parser.parse(input)
    } else {
        TextComponent::literal(input)
    }
}
pub fn parse_legacy_text_checked(input: &str, prefix: char) -> Result<TextComponent, TextError> {
    LegacyTextParser::new(prefix)?.parse_checked(input)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuError {
    InvalidRows,
    InvalidTitle,
    InvalidSlot,
    InvalidIcon,
    InvalidPage,
    Overflow,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuIcon {
    pub item_key: String,
    pub count: u8,
    pub lore: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuSlot<Action> {
    pub label: String,
    pub icon: Option<MenuIcon>,
    pub action: Option<Action>,
}
impl<Action> MenuSlot<Action> {
    pub fn action(label: impl Into<String>, action: Action) -> Self {
        Self {
            label: label.into(),
            icon: None,
            action: Some(action),
        }
    }
}
fn valid_icon(icon: &MenuIcon) -> bool {
    let Some((namespace, path)) = icon.item_key.split_once(':') else {
        return false;
    };
    !namespace.is_empty()
        && !path.is_empty()
        && icon.item_key.len() <= 256
        && namespace
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b))
        && path
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_./-".contains(&b))
        && (1..=99).contains(&icon.count)
        && icon.lore.len() <= 64
        && icon
            .lore
            .iter()
            .all(|s| s.len() <= 1024 && !s.contains('\0'))
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuClickDecision<Action> {
    Cancel,
    CancelAndRoute(Action),
    AllowBottomLocal,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickKind {
    Primary,
    Secondary,
    Shift,
    NumberKey,
    Double,
    Drop,
    SwapOffhand,
    CreativeClone,
    Unknown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuEvent {
    Top {
        slot: usize,
        kind: ClickKind,
    },
    Bottom {
        kind: ClickKind,
        native_isolated_local: bool,
    },
    Outside,
    Drag,
    Unknown,
}
pub struct DeclarativeMenu<Action> {
    rows: u8,
    title: String,
    slots: BTreeMap<usize, MenuSlot<Action>>,
    protect_all_slots: bool,
}
impl<Action> DeclarativeMenu<Action> {
    pub fn new(rows: u8, title: impl Into<String>) -> Result<Self, MenuError> {
        if !(1..=6).contains(&rows) {
            return Err(MenuError::InvalidRows);
        }
        let title = title.into();
        if title.len() > 1024 || title.contains('\0') {
            return Err(MenuError::InvalidTitle);
        }
        Ok(Self {
            rows,
            title,
            slots: BTreeMap::new(),
            protect_all_slots: true,
        })
    }
    pub fn rows(&self) -> u8 {
        self.rows
    }
    pub fn title(&self) -> &str {
        &self.title
    }
    pub fn width(&self) -> usize {
        usize::from(self.rows) * 9
    }
    pub fn slots(&self) -> &BTreeMap<usize, MenuSlot<Action>> {
        &self.slots
    }
    pub fn protects_all_slots(&self) -> bool {
        self.protect_all_slots
    }
    pub fn protect_all_slots(mut self, yes: bool) -> Self {
        self.protect_all_slots = yes;
        self
    }
    pub fn set_slot(
        &mut self,
        slot: usize,
        entry: MenuSlot<Action>,
    ) -> Result<Option<MenuSlot<Action>>, MenuError> {
        if slot >= self.width() {
            return Err(MenuError::InvalidSlot);
        }
        if entry.label.len() > 1024 || entry.label.contains('\0') {
            return Err(MenuError::InvalidTitle);
        }
        if entry.icon.as_ref().is_some_and(|i| !valid_icon(i)) {
            return Err(MenuError::InvalidIcon);
        }
        Ok(self.slots.insert(slot, entry))
    }
    pub fn remove_slot(&mut self, slot: usize) -> Result<Option<MenuSlot<Action>>, MenuError> {
        if slot >= self.width() {
            return Err(MenuError::InvalidSlot);
        }
        Ok(self.slots.remove(&slot))
    }
}
impl<Action: Clone> DeclarativeMenu<Action> {
    // Only an already classified top direct click may call this helper.
    // Native must cancel the inventory transaction before routing the action.
    pub fn handle_click(&self, slot: usize) -> MenuClickDecision<Action> {
        if slot >= self.width() {
            return MenuClickDecision::Cancel;
        }
        match self
            .slots
            .get(&slot)
            .and_then(|entry| entry.action.as_ref())
        {
            Some(action) => MenuClickDecision::CancelAndRoute(action.clone()),
            None => MenuClickDecision::Cancel,
        }
    }
    pub fn handle_event(&self, event: MenuEvent) -> MenuClickDecision<Action> {
        match event {
            MenuEvent::Top {
                slot,
                kind: ClickKind::Primary | ClickKind::Secondary,
            } => self.handle_click(slot),
            MenuEvent::Top {
                kind:
                    ClickKind::Shift
                    | ClickKind::NumberKey
                    | ClickKind::Double
                    | ClickKind::Drop
                    | ClickKind::SwapOffhand
                    | ClickKind::CreativeClone
                    | ClickKind::Unknown,
                ..
            } => MenuClickDecision::Cancel,
            MenuEvent::Bottom {
                kind: ClickKind::Primary | ClickKind::Secondary,
                native_isolated_local,
            } => {
                if !self.protect_all_slots && native_isolated_local {
                    MenuClickDecision::AllowBottomLocal
                } else {
                    MenuClickDecision::Cancel
                }
            }
            MenuEvent::Bottom {
                kind:
                    ClickKind::Shift
                    | ClickKind::NumberKey
                    | ClickKind::Double
                    | ClickKind::Drop
                    | ClickKind::SwapOffhand
                    | ClickKind::CreativeClone
                    | ClickKind::Unknown,
                ..
            } => MenuClickDecision::Cancel,
            MenuEvent::Outside | MenuEvent::Drag | MenuEvent::Unknown => MenuClickDecision::Cancel,
        }
    }
}

pub struct PaginatedMenu<T> {
    items: Vec<T>,
    content_slots: Vec<usize>,
    prev_slot: usize,
    next_slot: usize,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<'a, T> {
    pub index: usize,
    pub total_pages: usize,
    pub start: usize,
    pub end: usize,
    pub items: &'a [T],
    pub slots: &'a [usize],
    // (menu slot, destination page index)
    pub prev: Option<(usize, usize)>,
    pub next: Option<(usize, usize)>,
}
impl<T> PaginatedMenu<T> {
    pub fn new(items: Vec<T>, rows: u8) -> Result<Self, MenuError> {
        if !(1..=6).contains(&rows) {
            return Err(MenuError::InvalidRows);
        }
        let width = usize::from(rows) * 9;
        let prev_slot = width - 9;
        let next_slot = width - 1;
        let content_slots = (0..width)
            .filter(|n| *n != prev_slot && *n != next_slot)
            .collect();
        Ok(Self {
            items,
            content_slots,
            prev_slot,
            next_slot,
        })
    }
    pub fn page_size(&self) -> usize {
        self.content_slots.len()
    }
    pub fn navigation_slots(&self) -> (usize, usize) {
        (self.prev_slot, self.next_slot)
    }
    pub fn page_count(&self) -> usize {
        if self.items.is_empty() {
            1
        } else {
            1 + (self.items.len() - 1) / self.page_size()
        }
    }
    pub fn page(&self, index: usize) -> Result<Page<'_, T>, MenuError> {
        let total_pages = self.page_count();
        if index >= total_pages {
            return Err(MenuError::InvalidPage);
        }
        let start = index
            .checked_mul(self.page_size())
            .ok_or(MenuError::Overflow)?;
        let remaining = self
            .items
            .len()
            .checked_sub(start)
            .ok_or(MenuError::Overflow)?;
        let length = remaining.min(self.page_size());
        let end = start + length;
        Ok(Page {
            index,
            total_pages,
            start,
            end,
            items: &self.items[start..end],
            slots: &self.content_slots[..length],
            prev: index.checked_sub(1).map(|i| (self.prev_slot, i)),
            next: if index < total_pages - 1 {
                Some((self.next_slot, index + 1))
            } else {
                None
            },
        })
    }
    pub fn replace_items(&mut self, items: Vec<T>) {
        self.items = items;
    }
}

const MAX_CONFIG_KEYS: usize = 8192;
const MAX_CONFIG_PATH: usize = 256;
const MAX_CONFIG_VALUE: usize = 64 * 1024;
const MAX_CONFIG_LIST: usize = 1024;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigType {
    Bool,
    I64,
    F64,
    Str,
    StrList,
}
#[derive(Debug, Clone, PartialEq)]
pub enum ConfigValue {
    Bool(bool),
    I64(i64),
    F64(f64),
    Str(String),
    StrList(Vec<String>),
}
impl ConfigValue {
    pub fn value_type(&self) -> ConfigType {
        match self {
            Self::Bool(_) => ConfigType::Bool,
            Self::I64(_) => ConfigType::I64,
            Self::F64(_) => ConfigType::F64,
            Self::Str(_) => ConfigType::Str,
            Self::StrList(_) => ConfigType::StrList,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    InvalidPath(String),
    Missing(String),
    Mismatch {
        key: String,
        expected: ConfigType,
        actual: ConfigType,
    },
    PrefixConflict {
        key: String,
        existing: String,
    },
    NonFinite(String),
    ValueLimit(String),
    Capacity,
}
#[derive(Debug, Clone, Default)]
pub struct SimpleConfig {
    fields: BTreeMap<String, ConfigValue>,
}
fn valid_path(key: &str) -> Result<(), ConfigError> {
    if key.is_empty()
        || key.len() > MAX_CONFIG_PATH
        || key.split('.').count() > 32
        || key.split('.').any(|p| {
            p.is_empty()
                || !p
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
    {
        return Err(ConfigError::InvalidPath(key.into()));
    }
    Ok(())
}
fn valid_string(key: &str, s: &str) -> Result<usize, ConfigError> {
    if s.len() > MAX_CONFIG_VALUE || s.contains('\0') {
        return Err(ConfigError::ValueLimit(key.into()));
    }
    Ok(s.len())
}
fn valid_list(key: &str, list: &[String]) -> Result<(), ConfigError> {
    if list.len() > MAX_CONFIG_LIST {
        return Err(ConfigError::ValueLimit(key.into()));
    }
    let mut total = 0usize;
    for s in list {
        total = total
            .checked_add(valid_string(key, s)?)
            .ok_or_else(|| ConfigError::ValueLimit(key.into()))?;
        if total > MAX_CONFIG_VALUE {
            return Err(ConfigError::ValueLimit(key.into()));
        }
    }
    Ok(())
}
fn valid_value(key: &str, value: &ConfigValue) -> Result<(), ConfigError> {
    match value {
        ConfigValue::Bool(_) | ConfigValue::I64(_) => Ok(()),
        ConfigValue::F64(f) => {
            if f.is_finite() {
                Ok(())
            } else {
                Err(ConfigError::NonFinite(key.into()))
            }
        }
        ConfigValue::Str(s) => valid_string(key, s).map(|_| ()),
        ConfigValue::StrList(list) => valid_list(key, list),
    }
}
fn proper_prefix(short: &str, long: &str) -> bool {
    long.strip_prefix(short)
        .is_some_and(|rest| rest.starts_with('.'))
}
fn mismatch(key: &str, expected: ConfigType, value: &ConfigValue) -> ConfigError {
    ConfigError::Mismatch {
        key: key.into(),
        expected,
        actual: value.value_type(),
    }
}
impl SimpleConfig {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn fields(&self) -> &BTreeMap<String, ConfigValue> {
        &self.fields
    }
    pub fn set(
        &mut self,
        key: &str,
        value: ConfigValue,
    ) -> Result<Option<ConfigValue>, ConfigError> {
        valid_path(key)?;
        valid_value(key, &value)?;
        if !self.fields.contains_key(key) && self.fields.len() >= MAX_CONFIG_KEYS {
            return Err(ConfigError::Capacity);
        }
        for existing in self.fields.keys() {
            if proper_prefix(existing, key) || proper_prefix(key, existing) {
                return Err(ConfigError::PrefixConflict {
                    key: key.into(),
                    existing: existing.clone(),
                });
            }
        }
        Ok(self.fields.insert(key.into(), value))
    }
    pub fn remove(&mut self, key: &str) -> Result<Option<ConfigValue>, ConfigError> {
        valid_path(key)?;
        Ok(self.fields.remove(key))
    }
    fn find(&self, key: &str) -> Result<Option<&ConfigValue>, ConfigError> {
        valid_path(key)?;
        Ok(self.fields.get(key))
    }
    pub fn get_bool(&self, key: &str, default: Option<bool>) -> Result<bool, ConfigError> {
        if let Some(value) = self.find(key)? {
            if let ConfigValue::Bool(v) = value {
                Ok(*v)
            } else {
                Err(mismatch(key, ConfigType::Bool, value))
            }
        } else {
            default.ok_or_else(|| ConfigError::Missing(key.into()))
        }
    }
    pub fn get_i64(&self, key: &str, default: Option<i64>) -> Result<i64, ConfigError> {
        if let Some(value) = self.find(key)? {
            if let ConfigValue::I64(v) = value {
                Ok(*v)
            } else {
                Err(mismatch(key, ConfigType::I64, value))
            }
        } else {
            default.ok_or_else(|| ConfigError::Missing(key.into()))
        }
    }
    pub fn get_f64(&self, key: &str, default: Option<f64>) -> Result<f64, ConfigError> {
        let n = if let Some(value) = self.find(key)? {
            if let ConfigValue::F64(v) = value {
                *v
            } else {
                return Err(mismatch(key, ConfigType::F64, value));
            }
        } else {
            default.ok_or_else(|| ConfigError::Missing(key.into()))?
        };
        if n.is_finite() {
            Ok(n)
        } else {
            Err(ConfigError::NonFinite(key.into()))
        }
    }
    pub fn get_str<'a>(
        &'a self,
        key: &str,
        default: Option<&'a str>,
    ) -> Result<&'a str, ConfigError> {
        if let Some(value) = self.find(key)? {
            if let ConfigValue::Str(v) = value {
                Ok(v)
            } else {
                Err(mismatch(key, ConfigType::Str, value))
            }
        } else {
            let s = default.ok_or_else(|| ConfigError::Missing(key.into()))?;
            valid_string(key, s)?;
            Ok(s)
        }
    }
    pub fn get_str_list<'a>(
        &'a self,
        key: &str,
        default: Option<&'a [String]>,
    ) -> Result<&'a [String], ConfigError> {
        if let Some(value) = self.find(key)? {
            if let ConfigValue::StrList(v) = value {
                Ok(v)
            } else {
                Err(mismatch(key, ConfigType::StrList, value))
            }
        } else {
            let s = default.ok_or_else(|| ConfigError::Missing(key.into()))?;
            valid_list(key, s)?;
            Ok(s)
        }
    }
}

/// A finite vector in the current world's coordinate system.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MathError {
    NonFinite,
    Overflow,
    ZeroLength,
    InvalidBounds,
    Capacity,
}
impl Vec3 {
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
    fn checked(self) -> Result<Self, MathError> {
        if self.is_finite() {
            Ok(self)
        } else {
            Err(MathError::NonFinite)
        }
    }
    pub fn checked_add(self, other: Self) -> Result<Self, MathError> {
        Self::new(self.x + other.x, self.y + other.y, self.z + other.z).checked()
    }
    pub fn checked_sub(self, other: Self) -> Result<Self, MathError> {
        Self::new(self.x - other.x, self.y - other.y, self.z - other.z).checked()
    }
    pub fn scale(self, factor: f64) -> Result<Self, MathError> {
        Self::new(self.x * factor, self.y * factor, self.z * factor).checked()
    }
    pub fn dot(self, other: Self) -> Result<f64, MathError> {
        let v = self.x * other.x + self.y * other.y + self.z * other.z;
        if v.is_finite() {
            Ok(v)
        } else {
            Err(MathError::NonFinite)
        }
    }
    pub fn cross(self, other: Self) -> Result<Self, MathError> {
        Self::new(
            self.y * other.z - self.z * other.y,
            self.z * other.x - self.x * other.z,
            self.x * other.y - self.y * other.x,
        )
        .checked()
    }
    pub fn length(self) -> Result<f64, MathError> {
        let value = self.x.hypot(self.y).hypot(self.z);
        if value.is_finite() {
            Ok(value)
        } else {
            Err(MathError::NonFinite)
        }
    }
    pub fn normalized(self) -> Result<Self, MathError> {
        let norm = self.length()?;
        if norm == 0.0 {
            return Err(MathError::ZeroLength);
        }
        Self::new(self.x / norm, self.y / norm, self.z / norm).checked()
    }
    pub fn distance(self, other: Self) -> Result<f64, MathError> {
        self.checked_sub(other)?.length()
    }
    pub fn block_pos(self) -> Result<BlockPos, MathError> {
        fn floor(v: f64) -> Result<i32, MathError> {
            let v = v.floor();
            if !v.is_finite() {
                return Err(MathError::NonFinite);
            }
            if v < f64::from(i32::MIN) || v > f64::from(i32::MAX) {
                return Err(MathError::Overflow);
            }
            Ok(v as i32)
        }
        Ok(BlockPos::new(
            floor(self.x)?,
            floor(self.y)?,
            floor(self.z)?,
        ))
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}
impl BlockPos {
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }
    pub fn offset(self, x: i32, y: i32, z: i32) -> Result<Self, MathError> {
        Ok(Self::new(
            self.x.checked_add(x).ok_or(MathError::Overflow)?,
            self.y.checked_add(y).ok_or(MathError::Overflow)?,
            self.z.checked_add(z).ok_or(MathError::Overflow)?,
        ))
    }
    pub fn chunk(self) -> (i32, i32) {
        (self.x.div_euclid(16), self.z.div_euclid(16))
    }
    pub fn local(self) -> [u8; 3] {
        [
            self.x.rem_euclid(16) as u8,
            self.y.rem_euclid(16) as u8,
            self.z.rem_euclid(16) as u8,
        ]
    }
    pub fn center(self) -> Vec3 {
        Vec3::new(
            f64::from(self.x) + 0.5,
            f64::from(self.y) + 0.5,
            f64::from(self.z) + 0.5,
        )
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region3 {
    min: BlockPos,
    max: BlockPos,
}
impl Region3 {
    pub fn new(a: BlockPos, b: BlockPos) -> Self {
        Self {
            min: BlockPos::new(a.x.min(b.x), a.y.min(b.y), a.z.min(b.z)),
            max: BlockPos::new(a.x.max(b.x), a.y.max(b.y), a.z.max(b.z)),
        }
    }
    pub const fn min(self) -> BlockPos {
        self.min
    }
    pub const fn max(self) -> BlockPos {
        self.max
    }
    pub fn contains(self, p: BlockPos) -> bool {
        p.x >= self.min.x
            && p.x <= self.max.x
            && p.y >= self.min.y
            && p.y <= self.max.y
            && p.z >= self.min.z
            && p.z <= self.max.z
    }
    pub fn volume(self) -> Result<u64, MathError> {
        let dx = (i64::from(self.max.x) - i64::from(self.min.x) + 1) as u64;
        let dy = (i64::from(self.max.y) - i64::from(self.min.y) + 1) as u64;
        let dz = (i64::from(self.max.z) - i64::from(self.min.z) + 1) as u64;
        dx.checked_mul(dy)
            .and_then(|v| v.checked_mul(dz))
            .ok_or(MathError::Overflow)
    }
    pub fn intersects(self, other: Self) -> bool {
        self.min.x <= other.max.x
            && self.max.x >= other.min.x
            && self.min.y <= other.max.y
            && self.max.y >= other.min.y
            && self.min.z <= other.max.z
            && self.max.z >= other.min.z
    }
    /// Explicit bounded enumeration, lexicographic and no implicit world loads.
    pub fn positions(self, max: usize) -> Result<Vec<BlockPos>, MathError> {
        let volume = usize::try_from(self.volume()?).map_err(|_| MathError::Capacity)?;
        if volume > max || volume > 65_536 {
            return Err(MathError::Capacity);
        }
        let mut out = Vec::with_capacity(volume);
        for x in self.min.x..=self.max.x {
            for y in self.min.y..=self.max.y {
                for z in self.min.z..=self.max.z {
                    out.push(BlockPos::new(x, y, z));
                }
            }
        }
        Ok(out)
    }
}
impl Location {
    pub fn position(self) -> Vec3 {
        Vec3::new(self.x, self.y, self.z)
    }
    pub fn block_pos(self) -> Result<BlockPos, MathError> {
        self.position().block_pos()
    }
    pub fn translated(self, offset: Vec3) -> Result<Self, MathError> {
        if !self.is_finite() {
            return Err(MathError::NonFinite);
        }
        let p = self.position().checked_add(offset)?;
        Ok(Self::new(p.x, p.y, p.z, self.yaw, self.pitch))
    }
    /// Minecraft yaw 0 faces +Z; pitch +90 faces down.
    pub fn direction(self) -> Result<Vec3, MathError> {
        if !self.is_finite() || !(-90.0..=90.0).contains(&self.pitch) {
            return Err(MathError::InvalidBounds);
        }
        let yaw = f64::from(self.yaw).to_radians();
        let pitch = f64::from(self.pitch).to_radians();
        Vec3::new(
            -yaw.sin() * pitch.cos(),
            -pitch.sin(),
            yaw.cos() * pitch.cos(),
        )
        .checked()
    }
}

/// Stable world token supplied by the host, not inferred from coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ZoneWorld {
    pub uuid: [u8; 16],
    pub generation: u64,
}
#[derive(Debug, Clone, PartialEq)]
pub enum ZoneBounds {
    Aabb {
        min: Vec3,
        max: Vec3,
    },
    Cylinder {
        center_x: f64,
        center_z: f64,
        min_y: f64,
        max_y: f64,
        radius: f64,
    },
}
#[derive(Debug, Clone, PartialEq)]
pub struct ZoneRegion {
    world: ZoneWorld,
    bounds: ZoneBounds,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneError {
    InvalidBounds,
    Duplicate,
    Capacity,
    StaleSession,
    StaleMotion,
    UnknownZone,
}
impl ZoneRegion {
    pub fn new(world: ZoneWorld, bounds: ZoneBounds) -> Result<Self, ZoneError> {
        if world.generation == 0 || world.uuid == [0; 16] {
            return Err(ZoneError::InvalidBounds);
        }
        let valid = match &bounds {
            ZoneBounds::Aabb { min, max } => {
                min.is_finite()
                    && max.is_finite()
                    && min.x <= max.x
                    && min.y <= max.y
                    && min.z <= max.z
            }
            ZoneBounds::Cylinder {
                center_x,
                center_z,
                min_y,
                max_y,
                radius,
            } => {
                [center_x, center_z, min_y, max_y, radius]
                    .iter()
                    .all(|v| v.is_finite())
                    && *radius > 0.0
                    && *min_y <= *max_y
            }
        };
        if !valid {
            return Err(ZoneError::InvalidBounds);
        }
        Ok(Self { world, bounds })
    }
    pub fn contains(&self, world: ZoneWorld, p: Vec3) -> bool {
        if world != self.world || !p.is_finite() {
            return false;
        }
        match &self.bounds {
            ZoneBounds::Aabb { min, max } => {
                p.x >= min.x
                    && p.x <= max.x
                    && p.y >= min.y
                    && p.y <= max.y
                    && p.z >= min.z
                    && p.z <= max.z
            }
            ZoneBounds::Cylinder {
                center_x,
                center_z,
                min_y,
                max_y,
                radius,
            } => {
                p.y >= *min_y && p.y <= *max_y && (p.x - center_x).hypot(p.z - center_z) <= *radius
            }
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZoneChange<K> {
    Enter(K),
    Leave(K),
}
struct ZoneVisit<K> {
    generation: u64,
    sequence: u64,
    closed: bool,
    zones: BTreeSet<K>,
}
/// Evaluate accepted motion snapshots only. The host still owns actual
/// movement authorization and event delivery.
pub struct ZoneTracker<K: Ord> {
    regions: BTreeMap<K, ZoneRegion>,
    visits: BTreeMap<PlayerUuid, ZoneVisit<K>>,
}
impl<K: Ord + Clone> Default for ZoneTracker<K> {
    fn default() -> Self {
        Self::new()
    }
}
impl<K: Ord + Clone> ZoneTracker<K> {
    pub fn new() -> Self {
        Self {
            regions: BTreeMap::new(),
            visits: BTreeMap::new(),
        }
    }
    pub fn insert(&mut self, id: K, region: ZoneRegion) -> Result<(), ZoneError> {
        if self.regions.contains_key(&id) {
            return Err(ZoneError::Duplicate);
        }
        if self.regions.len() >= 4096 {
            return Err(ZoneError::Capacity);
        }
        self.regions.insert(id, region);
        Ok(())
    }
    pub fn remove(&mut self, id: &K) -> Result<Vec<(SessionKey, ZoneChange<K>)>, ZoneError> {
        if self.regions.remove(id).is_none() {
            return Err(ZoneError::UnknownZone);
        }
        let mut events = Vec::new();
        for (&uuid, visit) in &mut self.visits {
            if visit.zones.remove(id) {
                events.push((
                    SessionKey {
                        uuid,
                        generation: visit.generation,
                    },
                    ZoneChange::Leave(id.clone()),
                ));
            }
        }
        Ok(events)
    }
    pub fn observe_motion(
        &mut self,
        session: SessionKey,
        sequence: u64,
        world: ZoneWorld,
        position: Vec3,
    ) -> Result<Vec<ZoneChange<K>>, ZoneError> {
        if session.generation == 0 || world.generation == 0 || !position.is_finite() {
            return Err(ZoneError::InvalidBounds);
        }
        if let Some(old) = self.visits.get(&session.uuid) {
            if session.generation < old.generation
                || (session.generation == old.generation && old.closed)
            {
                return Err(ZoneError::StaleSession);
            }
            if session.generation == old.generation && sequence <= old.sequence {
                return Err(ZoneError::StaleMotion);
            }
        } else if self.visits.len() >= MAX_SESSION_KEYS {
            return Err(ZoneError::Capacity);
        }
        let next: BTreeSet<K> = self
            .regions
            .iter()
            .filter(|(_, r)| r.contains(world, position))
            .map(|(id, _)| id.clone())
            .collect();
        let old = self
            .visits
            .get(&session.uuid)
            .filter(|v| v.generation == session.generation)
            .map(|v| v.zones.clone())
            .unwrap_or_default();
        let changes = old
            .difference(&next)
            .cloned()
            .map(ZoneChange::Leave)
            .chain(next.difference(&old).cloned().map(ZoneChange::Enter))
            .collect();
        self.visits.insert(
            session.uuid,
            ZoneVisit {
                generation: session.generation,
                sequence,
                closed: false,
                zones: next,
            },
        );
        Ok(changes)
    }
    pub fn disconnect(&mut self, session: SessionKey) -> Result<Vec<ZoneChange<K>>, ZoneError> {
        let visit = self
            .visits
            .get_mut(&session.uuid)
            .ok_or(ZoneError::StaleSession)?;
        if session.generation != visit.generation {
            return Err(ZoneError::StaleSession);
        }
        visit.closed = true;
        Ok(std::mem::take(&mut visit.zones)
            .into_iter()
            .map(ZoneChange::Leave)
            .collect())
    }
}

/// Input request identity fences chat/anvil/dialog responses across reconnects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptChannel {
    Chat,
    Anvil,
    Dialog,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptToken {
    pub session: SessionKey,
    pub nonce: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptRule {
    Text { min_chars: usize, max_chars: usize },
    Integer { min: i64, max: i64 },
    Choice(BTreeSet<String>),
    Boolean,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptValue {
    Text(String),
    Integer(i64),
    Choice(String),
    Boolean(bool),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptError {
    Invalid,
    Capacity,
    Stale,
    Expired,
    ClockRegression,
    WrongChannel,
    Rejected,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptRequest {
    pub token: PromptToken,
    pub channel: PromptChannel,
    pub message: String,
    pub rule: PromptRule,
    pub deadline: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptOutcome {
    Completed(PromptValue),
    Cancelled,
    Expired,
}
/// Pure request lifecycle; the host opens UI, provides trusted session input,
/// and consumes returned actions. Never intercepts or sends chat itself.
pub struct PromptInput {
    requests: BTreeMap<PlayerUuid, PromptRequest>,
    watermark: BTreeMap<PlayerUuid, Watermark>,
    clock: Option<u64>,
    next_nonce: u64,
}
impl Default for PromptInput {
    fn default() -> Self {
        Self::new()
    }
}
impl PromptInput {
    pub fn new() -> Self {
        Self {
            requests: BTreeMap::new(),
            watermark: BTreeMap::new(),
            clock: None,
            next_nonce: 1,
        }
    }
    fn tick(&mut self, now: u64) -> Result<(), PromptError> {
        if self.clock.is_some_and(|old| now < old) {
            return Err(PromptError::ClockRegression);
        }
        self.clock = Some(now);
        Ok(())
    }
    pub fn begin(
        &mut self,
        session: SessionKey,
        channel: PromptChannel,
        message: String,
        rule: PromptRule,
        now: u64,
        ttl: u64,
    ) -> Result<PromptRequest, PromptError> {
        self.tick(now)?;
        if session.generation == 0
            || ttl == 0
            || message.is_empty()
            || message.len() > 4096
            || message.chars().any(char::is_control)
        {
            return Err(PromptError::Invalid);
        }
        let valid = match &rule {
            PromptRule::Text {
                min_chars,
                max_chars,
            } => *min_chars <= *max_chars && *max_chars <= 4096,
            PromptRule::Integer { min, max } => min <= max,
            PromptRule::Choice(v) => {
                !v.is_empty()
                    && v.len() <= 128
                    && v.iter().all(|s| {
                        !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control)
                    })
            }
            PromptRule::Boolean => true,
        };
        if !valid {
            return Err(PromptError::Invalid);
        }
        if let Some(w) = self.watermark.get(&session.uuid) {
            if session.generation < w.generation || (session.generation == w.generation && w.closed)
            {
                return Err(PromptError::Stale);
            }
        } else if self.watermark.len() >= MAX_SESSION_KEYS {
            return Err(PromptError::Capacity);
        }
        let deadline = now.checked_add(ttl).ok_or(PromptError::Invalid)?;
        let nonce = self.next_nonce;
        self.next_nonce = nonce.checked_add(1).ok_or(PromptError::Capacity)?;
        let request = PromptRequest {
            token: PromptToken { session, nonce },
            channel,
            message,
            rule,
            deadline,
        };
        self.watermark.insert(
            session.uuid,
            Watermark {
                generation: session.generation,
                closed: false,
            },
        );
        self.requests.insert(session.uuid, request.clone());
        Ok(request)
    }
    pub fn submit(
        &mut self,
        token: PromptToken,
        channel: PromptChannel,
        input: &str,
        now: u64,
    ) -> Result<PromptOutcome, PromptError> {
        self.tick(now)?;
        let r = self
            .requests
            .get(&token.session.uuid)
            .ok_or(PromptError::Stale)?;
        if r.token != token {
            return Err(PromptError::Stale);
        }
        if now >= r.deadline {
            self.requests.remove(&token.session.uuid);
            return Ok(PromptOutcome::Expired);
        }
        if r.channel != channel {
            return Err(PromptError::WrongChannel);
        }
        if input.len() > 16_384 || input.chars().any(char::is_control) {
            return Err(PromptError::Rejected);
        }
        let value = match &r.rule {
            PromptRule::Text {
                min_chars,
                max_chars,
            } => {
                let n = input.chars().count();
                if n < *min_chars || n > *max_chars {
                    return Err(PromptError::Rejected);
                }
                PromptValue::Text(input.into())
            }
            PromptRule::Integer { min, max } => {
                let n = input.parse::<i64>().map_err(|_| PromptError::Rejected)?;
                if n < *min || n > *max {
                    return Err(PromptError::Rejected);
                }
                PromptValue::Integer(n)
            }
            PromptRule::Choice(values) => {
                if !values.contains(input) {
                    return Err(PromptError::Rejected);
                }
                PromptValue::Choice(input.into())
            }
            PromptRule::Boolean => {
                if input.eq_ignore_ascii_case("true") {
                    PromptValue::Boolean(true)
                } else if input.eq_ignore_ascii_case("false") {
                    PromptValue::Boolean(false)
                } else {
                    return Err(PromptError::Rejected);
                }
            }
        };
        self.requests.remove(&token.session.uuid);
        Ok(PromptOutcome::Completed(value))
    }
    pub fn cancel(&mut self, token: PromptToken) -> Result<PromptOutcome, PromptError> {
        if self
            .requests
            .get(&token.session.uuid)
            .is_none_or(|r| r.token != token)
        {
            return Err(PromptError::Stale);
        }
        self.requests.remove(&token.session.uuid);
        Ok(PromptOutcome::Cancelled)
    }
    pub fn disconnect(&mut self, session: SessionKey) -> Result<Option<PromptToken>, PromptError> {
        let w = self
            .watermark
            .get_mut(&session.uuid)
            .ok_or(PromptError::Stale)?;
        if w.generation != session.generation {
            return Err(PromptError::Stale);
        }
        w.closed = true;
        Ok(self.requests.remove(&session.uuid).map(|r| r.token))
    }
    pub fn expire(&mut self, now: u64) -> Result<Vec<PromptToken>, PromptError> {
        self.tick(now)?;
        let mut out = Vec::new();
        self.requests.retain(|_, r| {
            if now >= r.deadline {
                out.push(r.token);
                false
            } else {
                true
            }
        });
        Ok(out)
    }
}

/// Help content is returned only for permissions the native caller has
/// actually granted; indexes never bypass the filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpTopic {
    pub name: String,
    pub summary: String,
    pub details: String,
    pub permission: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpError {
    Invalid,
    Duplicate,
    Capacity,
}
#[derive(Default)]
pub struct HelpRegistry {
    topics: BTreeMap<String, HelpTopic>,
}
impl HelpRegistry {
    pub fn new() -> Self {
        Self::default()
    }
    fn permitted(topic: &HelpTopic, permissions: &BTreeSet<String>) -> bool {
        topic
            .permission
            .as_ref()
            .is_none_or(|p| permissions.contains(p))
    }
    pub fn insert(&mut self, topic: HelpTopic) -> Result<(), HelpError> {
        if topic.name.is_empty()
            || topic.name.len() > 128
            || topic.name.chars().any(char::is_control)
            || topic.summary.len() > 1024
            || topic.details.len() > 16_384
            || topic
                .permission
                .as_ref()
                .is_some_and(|p| p.is_empty() || p.len() > 256 || p.chars().any(char::is_control))
        {
            return Err(HelpError::Invalid);
        }
        let key = topic.name.to_ascii_lowercase();
        if self.topics.contains_key(&key) {
            return Err(HelpError::Duplicate);
        }
        if self.topics.len() >= 4096 {
            return Err(HelpError::Capacity);
        }
        self.topics.insert(key, topic);
        Ok(())
    }
    pub fn get(&self, name: &str, permissions: &BTreeSet<String>) -> Option<&HelpTopic> {
        self.topics
            .get(&name.to_ascii_lowercase())
            .filter(|t| Self::permitted(t, permissions))
    }
    pub fn search(
        &self,
        prefix: &str,
        permissions: &BTreeSet<String>,
        limit: usize,
    ) -> Result<Vec<&HelpTopic>, HelpError> {
        if prefix.len() > 128 || limit > 256 {
            return Err(HelpError::Capacity);
        }
        let p = prefix.to_ascii_lowercase();
        Ok(self
            .topics
            .range(p.clone()..)
            .take_while(|(k, _)| k.starts_with(&p))
            .filter(|(_, t)| Self::permitted(t, permissions))
            .take(limit)
            .map(|(_, t)| t)
            .collect())
    }
}

/// Dependency-free Minecraft namespaced identifier, normalized only when
/// no explicit namespace is supplied.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NamespacedKey(String);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UtilError {
    InvalidKey,
    InvalidBounds,
    Overflow,
    Capacity,
}
impl NamespacedKey {
    pub fn new(value: &str) -> Result<Self, UtilError> {
        let (namespace, path) = value.split_once(':').unwrap_or(("minecraft", value));
        let canonical_len = namespace
            .len()
            .checked_add(1)
            .and_then(|n| n.checked_add(path.len()));
        if canonical_len.is_none_or(|n| n > crate::data_components::MAX_IDENTIFIER_BYTES) {
            return Err(UtilError::InvalidKey);
        }
        let ns = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b);
        if namespace.is_empty()
            || path.is_empty()
            || !namespace.bytes().all(ns)
            || !path.bytes().all(|b| ns(b) || b == b'/')
        {
            return Err(UtilError::InvalidKey);
        }
        Ok(Self(format!("{namespace}:{path}")))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
/// Character-boundary-safe, deterministic pagination. It intentionally does
/// not claim grapheme or Minecraft glyph pixel-width measurement.
pub struct ChatPaginator {
    lines: Vec<String>,
    lines_per_page: usize,
}
impl ChatPaginator {
    pub fn new(
        text: &str,
        max_chars_per_line: usize,
        lines_per_page: usize,
    ) -> Result<Self, UtilError> {
        if text.len() > 256 * 1024
            || max_chars_per_line == 0
            || max_chars_per_line > 4096
            || lines_per_page == 0
            || lines_per_page > 256
        {
            return Err(UtilError::InvalidBounds);
        }
        let mut lines = Vec::new();
        for line in text.split('\n') {
            let mut current = String::new();
            let mut n = 0;
            for ch in line.chars() {
                if n == max_chars_per_line {
                    if lines.len() == 65_536 {
                        return Err(UtilError::Capacity);
                    }
                    lines.push(std::mem::take(&mut current));
                    n = 0;
                }
                current.push(ch);
                n += 1;
            }
            if lines.len() == 65_536 {
                return Err(UtilError::Capacity);
            }
            lines.push(current);
        }
        Ok(Self {
            lines,
            lines_per_page,
        })
    }
    pub fn page_count(&self) -> usize {
        self.lines.len().div_ceil(self.lines_per_page)
    }
    pub fn page(&self, index: usize) -> Option<&[String]> {
        let start = index.checked_mul(self.lines_per_page)?;
        if start >= self.lines.len() {
            return None;
        }
        Some(
            &self.lines[start
                ..start
                    .saturating_add(self.lines_per_page)
                    .min(self.lines.len())],
        )
    }
}
pub struct UtilMisc;
impl UtilMisc {
    pub fn clamp_i64(value: i64, min: i64, max: i64) -> Result<i64, UtilError> {
        if min > max {
            Err(UtilError::InvalidBounds)
        } else {
            Ok(value.clamp(min, max))
        }
    }
    pub fn ticks_to_millis(ticks: u64, tick_millis: u64) -> Result<u64, UtilError> {
        if tick_millis == 0 {
            return Err(UtilError::InvalidBounds);
        }
        ticks.checked_mul(tick_millis).ok_or(UtilError::Overflow)
    }
    pub fn ceil_millis_to_ticks(millis: u64, tick_millis: u64) -> Result<u64, UtilError> {
        if tick_millis == 0 {
            return Err(UtilError::InvalidBounds);
        }
        Ok(millis.div_ceil(tick_millis))
    }
    pub fn sorted_unique<T: Ord>(
        items: impl IntoIterator<Item = T>,
        max: usize,
    ) -> Result<Vec<T>, UtilError> {
        if max > 65_536 {
            return Err(UtilError::Capacity);
        }
        let mut set = BTreeSet::new();
        let mut seen = 0usize;
        for item in items {
            seen += 1;
            if seen > max {
                return Err(UtilError::Capacity);
            }
            set.insert(item);
        }
        Ok(set.into_iter().collect())
    }
}

impl std::fmt::Display for ScopedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for ScopedError {}
impl std::fmt::Display for CooldownError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for CooldownError {}
impl std::fmt::Display for TextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for TextError {}
impl std::fmt::Display for MenuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for MenuError {}
impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for ConfigError {}

#[cfg(test)]
mod tests {
    #[test]
    fn prompt_session_fencing_timeout_channel_and_validation() {
        let a = SessionKey {
            uuid: [4; 16],
            generation: 1,
        };
        let b = SessionKey { generation: 2, ..a };
        let mut prompt = PromptInput::new();
        let request = prompt
            .begin(
                a,
                PromptChannel::Chat,
                "Number?".into(),
                PromptRule::Integer { min: 1, max: 10 },
                100,
                5,
            )
            .unwrap();
        assert_eq!(
            prompt.submit(request.token, PromptChannel::Dialog, "3", 101),
            Err(PromptError::WrongChannel)
        );
        assert_eq!(
            prompt.submit(request.token, PromptChannel::Chat, "99", 102),
            Err(PromptError::Rejected)
        );
        assert_eq!(
            prompt.submit(request.token, PromptChannel::Chat, "5", 103),
            Ok(PromptOutcome::Completed(PromptValue::Integer(5)))
        );
        let old = prompt
            .begin(
                a,
                PromptChannel::Chat,
                "Text?".into(),
                PromptRule::Text {
                    min_chars: 1,
                    max_chars: 8,
                },
                104,
                5,
            )
            .unwrap();
        assert_eq!(prompt.disconnect(a).unwrap(), Some(old.token));
        assert_eq!(
            prompt.submit(old.token, PromptChannel::Chat, "x", 105),
            Err(PromptError::Stale)
        );
        let new = prompt
            .begin(
                b,
                PromptChannel::Dialog,
                "Text?".into(),
                PromptRule::Text {
                    min_chars: 1,
                    max_chars: 8,
                },
                105,
                2,
            )
            .unwrap();
        assert_eq!(prompt.expire(107).unwrap(), vec![new.token]);
    }
    #[test]
    fn actual_geometry_zone_membership_and_stale_motion() {
        let world = ZoneWorld {
            uuid: [1; 16],
            generation: 1,
        };
        let other = ZoneWorld {
            uuid: [2; 16],
            generation: 1,
        };
        let s = SessionKey {
            uuid: [3; 16],
            generation: 1,
        };
        let mut tracker = ZoneTracker::new();
        tracker
            .insert(
                "square",
                ZoneRegion::new(
                    world,
                    ZoneBounds::Aabb {
                        min: Vec3::new(0., 0., 0.),
                        max: Vec3::new(2., 2., 2.),
                    },
                )
                .unwrap(),
            )
            .unwrap();
        assert_eq!(
            tracker
                .observe_motion(s, 1, world, Vec3::new(1., 1., 1.))
                .unwrap(),
            vec![ZoneChange::Enter("square")]
        );
        assert_eq!(
            tracker.observe_motion(s, 1, world, Vec3::new(2., 1., 1.)),
            Err(ZoneError::StaleMotion)
        );
        assert_eq!(
            tracker
                .observe_motion(s, 2, other, Vec3::new(1., 1., 1.))
                .unwrap(),
            vec![ZoneChange::Leave("square")]
        );
        assert!(tracker.disconnect(s).unwrap().is_empty());
        assert_eq!(
            tracker.observe_motion(s, 3, world, Vec3::new(1., 1., 1.)),
            Err(ZoneError::StaleSession)
        );
        let p = Vec3::new(-0.1, 64.9, -16.1).block_pos().unwrap();
        assert_eq!(p, BlockPos::new(-1, 64, -17));
        assert_eq!(p.chunk(), (-1, -2));
        assert_eq!(p.local(), [15, 0, 15]);
        let reg = Region3::new(BlockPos::new(-1, 0, 0), BlockPos::new(1, 1, 0));
        assert_eq!(reg.volume().unwrap(), 6);
        assert_eq!(reg.positions(6).unwrap().len(), 6);
        assert_eq!(
            Vec3::new(0., 0., 0.).normalized(),
            Err(MathError::ZeroLength)
        );
        let d = Location::new(0., 0., 0., 90., 0.).direction().unwrap();
        assert!((d.x + 1.).abs() < 1e-10);
    }
    #[test]
    fn help_permissions_and_bound_utilities() {
        let mut help = HelpRegistry::new();
        help.insert(HelpTopic {
            name: "admin".into(),
            summary: "Admin".into(),
            details: "Privileged".into(),
            permission: Some("op".into()),
        })
        .unwrap();
        help.insert(HelpTopic {
            name: "about".into(),
            summary: "About".into(),
            details: "Public".into(),
            permission: None,
        })
        .unwrap();
        assert!(help.get("admin", &BTreeSet::new()).is_none());
        assert_eq!(help.search("a", &BTreeSet::new(), 10).unwrap().len(), 1);
        assert_eq!(
            help.search("a", &BTreeSet::from(["op".into()]), 10)
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            NamespacedKey::new("stone").unwrap().as_str(),
            "minecraft:stone"
        );
        assert!(NamespacedKey::new("bad:bad:bad").is_err());
        let page = ChatPaginator::new("abcdef\n日本", 3, 2).unwrap();
        assert_eq!(page.page(0).unwrap(), &["abc", "def"]);
        assert_eq!(page.page(1).unwrap(), &["日本"]);
        assert_eq!(UtilMisc::ceil_millis_to_ticks(51, 50), Ok(2));
        assert_eq!(
            UtilMisc::ticks_to_millis(u64::MAX, 50),
            Err(UtilError::Overflow)
        );
        assert_eq!(
            UtilMisc::sorted_unique([3, 1, 3, 2], 4).unwrap(),
            vec![1, 2, 3]
        );
    }

    use super::*;
    fn unavailable(_: &PlayerRef) -> Result<SessionKey, ScopedError> {
        Err(ScopedError::UnavailableIdentity)
    }
    fn key(uuid: u8, generation: u64) -> SessionKey {
        SessionKey {
            uuid: [uuid; 16],
            generation,
        }
    }
    #[test]
    fn scoped_generation_fences() {
        let mut map = PlayerScoped::new(unavailable);
        let a = key(1, 1);
        let b = key(1, 2);
        assert_eq!(map.insert_key(a, 10).unwrap(), None);
        assert_eq!(map.get_key(a), Some(&10));
        assert_eq!(map.get_key(b), None);
        map.observe_key(b).unwrap();
        assert_eq!(map.get_key(a), None);
        assert!(map.is_empty());
        assert_eq!(map.insert_key(b, 20).unwrap(), None);
        assert_eq!(map.insert_key(a, 30), Err(ScopedError::StaleGeneration));
        assert_eq!(map.remove_key(a), Err(ScopedError::StaleGeneration));
        assert_eq!(map.close_key(a), Err(ScopedError::StaleGeneration));
        assert_eq!(map.get_key(b), Some(&20));
    }
    #[test]
    fn scoped_retain_and_closed_tombstone() {
        let mut map = PlayerScoped::with_limit(unavailable, 2).unwrap();
        let a = key(1, 1);
        let b = key(2, 1);
        map.insert_key(a, 10).unwrap();
        map.observe_key(b).unwrap();
        map.retain_online(|k| k != a && k != b);
        assert!(map.is_empty());
        assert_eq!(map.insert_key(a, 11), Err(ScopedError::ClosedSession));
        assert_eq!(map.insert_key(b, 20), Err(ScopedError::ClosedSession));
        assert_eq!(map.insert_key(key(3, 1), 30), Err(ScopedError::Capacity));
        assert_eq!(map.insert_key(key(1, 2), 40).unwrap(), None);
        assert_eq!(map.clear_session([1; 16]), Some(40));
    }
    #[test]
    fn scoped_lazy_init_and_mutation() {
        let mut map = PlayerScoped::new(unavailable);
        let a = key(1, 1);
        let mut called = 0;
        *map.get_or_insert_key(a, || {
            called += 1;
            3
        })
        .unwrap() += 2;
        assert_eq!(
            *map.get_or_insert_key(a, || {
                called += 1;
                10
            })
            .unwrap(),
            5
        );
        assert_eq!(called, 1);
        assert_eq!(map.get_mut_key(a).unwrap().map(|v| *v), Some(5));
        assert_eq!(map.remove_key(a).unwrap(), Some(5));
        assert!(map.get_key(a).is_none());
        assert_eq!(map.close_key(a).unwrap(), None);
        assert!(matches!(
            map.get_or_insert_key(a, || 10),
            Err(ScopedError::ClosedSession)
        ));
    }
    #[test]
    fn cooldown_acquire_remaining_expiry_prune() {
        let mut m = CooldownMap::new();
        let p = [0; 16];
        assert_eq!(m.try_acquire(p, "a", 5, 10), Ok(()));
        assert_eq!(m.remaining(p, &"a", 8), 7);
        assert_eq!(m.try_acquire(p, "a", 8, 99), Err(7));
        assert_eq!(m.try_acquire(p, "b", 8, 2), Ok(()));
        assert_eq!(m.prune_expired(10).unwrap(), 1);
        assert_eq!(m.remaining(p, &"a", 15), 0);
        assert_eq!(m.try_acquire(p, "a", 15, 0), Ok(()));
        assert!(!m.reset(p, &"a"));
    }
    #[test]
    fn cooldown_near_u64_max_and_clock_regression() {
        let mut m = CooldownMap::new();
        let p = [3; 16];
        assert_eq!(m.try_acquire_checked(p, 1, u64::MAX - 3, 10), Ok(()));
        assert_eq!(m.remaining_checked(p, &1, u64::MAX).unwrap(), 7);
        assert_eq!(
            m.try_acquire_checked(p, 1, u64::MAX, 1),
            Err(CooldownError::Remaining(7))
        );
        assert_eq!(m.prune_expired(u64::MAX).unwrap(), 0);
        assert!(matches!(
            m.try_acquire_checked(p, 2, 0, 1),
            Err(CooldownError::ClockRegression { .. })
        ));
        assert_eq!(m.try_acquire(p, 2, 0, 1), Err(COOLDOWN_INVALID_CLOCK));
    }
    #[test]
    fn all_named_colors() {
        let colors = [
            NamedColor::Black,
            NamedColor::DarkBlue,
            NamedColor::DarkGreen,
            NamedColor::DarkAqua,
            NamedColor::DarkRed,
            NamedColor::DarkPurple,
            NamedColor::Gold,
            NamedColor::Gray,
            NamedColor::DarkGray,
            NamedColor::Blue,
            NamedColor::Green,
            NamedColor::Aqua,
            NamedColor::Red,
            NamedColor::LightPurple,
            NamedColor::Yellow,
            NamedColor::White,
        ];
        for (code, color) in "0123456789abcdef".chars().zip(colors) {
            let s = format!("§{code}Z");
            let c = parse_legacy_text(&s, '§');
            assert_eq!(c.to_plain_text(), "Z");
            assert_eq!(c.rendered_spans().unwrap()[0].style.color, Some(color));
            assert_eq!(c.to_legacy_section_string().unwrap(), s);
        }
    }
    #[test]
    fn all_format_codes_and_reset() {
        let c = parse_legacy_text("§l§oA§n§m§kB§cC§rD", '§');
        let s = c.rendered_spans().unwrap();
        assert_eq!(c.to_plain_text(), "ABCD");
        assert!(s[0].style.bold && s[0].style.italic);
        assert!(s[1].style.underlined && s[1].style.strikethrough && s[1].style.obfuscated);
        assert_eq!(
            s[2].style,
            ResolvedStyle {
                color: Some(NamedColor::Red),
                ..ResolvedStyle::default()
            }
        );
        assert_eq!(s[3].style, ResolvedStyle::default());
    }
    #[test]
    fn hex_both_prefixes() {
        let c = parse_legacy_text("§X§a§B§0§1§2§Fhello", '§');
        assert_eq!(c.to_plain_text(), "hello");
        assert_eq!(
            c.rendered_spans().unwrap()[0].style.color,
            Some(NamedColor::Hex(0xab012f))
        );
        assert_eq!(c.to_legacy_section_string().unwrap(), "§x§a§b§0§1§2§fhello");
        let a = parse_legacy_text("&x&0&0&f&f&0&0Z", '&');
        assert_eq!(
            a.rendered_spans().unwrap()[0].style.color,
            Some(NamedColor::Hex(0x00ff00))
        );
        assert_eq!(a.to_plain_text(), "Z");
    }
    #[test]
    fn malformed_hex_preserves_candidate() {
        let c = parse_legacy_text("§x§1§2§z§aX§cY", '§');
        assert_eq!(c.to_plain_text(), "§x§1§2§z§aXY");
        let spans = c.rendered_spans().unwrap();
        assert_eq!(spans[0].style.color, None);
        assert_eq!(spans[1].style.color, Some(NamedColor::Red));
        assert_eq!(
            c.to_legacy_section_string(),
            Err(TextError::AmbiguousLegacyLiteral)
        );
        assert_eq!(parse_legacy_text("&qA&", '&').to_plain_text(), "&qA&");
        assert!(matches!(
            parse_legacy_text_checked("x", '!'),
            Err(TextError::InvalidPrefix)
        ));
    }
    #[test]
    fn text_style_inheritance_and_abi_gap() {
        let c = TextComponent::literal("a")
            .color(NamedColor::Red)
            .bold(true)
            .click(ClickAction::SuggestCommand("/test".into()))
            .append(
                TextComponent::literal("b")
                    .bold(false)
                    .hover(HoverAction::ShowText("info".into())),
            );
        let spans = c.rendered_spans().unwrap();
        assert_eq!(spans[1].style.color, Some(NamedColor::Red));
        assert!(spans[0].style.bold);
        assert!(!spans[1].style.bold);
        assert_eq!(spans[0].click, spans[1].click);
        assert_eq!(c.to_legacy_section_string().unwrap(), "§c§la§cb");
        assert!(matches!(c.to_chat_text(), Err(TextError::AbiUnavailable)));
    }
    #[test]
    fn menu_routing_protects_unmapped() {
        let mut m = DeclarativeMenu::new(1, "menu").unwrap();
        m.set_slot(4, MenuSlot::action("open", 42)).unwrap();
        assert_eq!(m.handle_click(4), MenuClickDecision::CancelAndRoute(42));
        assert_eq!(m.handle_click(3), MenuClickDecision::Cancel);
        assert_eq!(m.handle_click(9), MenuClickDecision::Cancel);
        assert_eq!(
            m.set_slot(10, MenuSlot::action("bad", 0)),
            Err(MenuError::InvalidSlot)
        );
        assert!(
            m.set_slot(
                1,
                MenuSlot {
                    label: "item".into(),
                    action: None,
                    icon: Some(MenuIcon {
                        item_key: "minecraft:stone".into(),
                        count: 1,
                        lore: vec![]
                    })
                }
            )
            .is_ok()
        );
    }
    #[test]
    fn menu_rejects_nonlocal_transfers() {
        let mut m = DeclarativeMenu::new(1, "menu")
            .unwrap()
            .protect_all_slots(false);
        m.set_slot(4, MenuSlot::action("open", 42)).unwrap();
        for kind in [
            ClickKind::Shift,
            ClickKind::NumberKey,
            ClickKind::Double,
            ClickKind::Drop,
            ClickKind::SwapOffhand,
            ClickKind::CreativeClone,
            ClickKind::Unknown,
        ] {
            assert_eq!(
                m.handle_event(MenuEvent::Top { slot: 4, kind }),
                MenuClickDecision::Cancel
            );
            assert_eq!(
                m.handle_event(MenuEvent::Bottom {
                    kind,
                    native_isolated_local: true
                }),
                MenuClickDecision::Cancel
            );
        }
        assert_eq!(m.handle_event(MenuEvent::Drag), MenuClickDecision::Cancel);
        assert_eq!(
            m.handle_event(MenuEvent::Unknown),
            MenuClickDecision::Cancel
        );
        assert_eq!(
            m.handle_event(MenuEvent::Bottom {
                kind: ClickKind::Primary,
                native_isolated_local: false
            }),
            MenuClickDecision::Cancel
        );
        assert_eq!(
            m.handle_event(MenuEvent::Bottom {
                kind: ClickKind::Primary,
                native_isolated_local: true
            }),
            MenuClickDecision::AllowBottomLocal
        );
    }
    #[test]
    fn pagination_edges() {
        let mut p = PaginatedMenu::new(Vec::<i32>::new(), 1).unwrap();
        assert_eq!(p.page_count(), 1);
        assert!(p.page(0).unwrap().items.is_empty());
        assert_eq!(p.navigation_slots(), (0, 8));
        assert_eq!(p.page_size(), 7);
        p.replace_items((0..7).collect());
        assert_eq!(p.page_count(), 1);
        assert_eq!(p.page(0).unwrap().next, None);
        p.replace_items((0..8).collect());
        assert_eq!(p.page_count(), 2);
        let page = p.page(1).unwrap();
        assert_eq!((page.start, page.end), (7, 8));
        assert_eq!(page.items, &[7]);
        assert_eq!(page.prev, Some((0, 0)));
        assert_eq!(page.next, None);
        assert_eq!(p.page(2), Err(MenuError::InvalidPage));
    }
    #[test]
    fn config_strict_accessors() {
        let mut c = SimpleConfig::new();
        c.set("ui.enabled", ConfigValue::Bool(true)).unwrap();
        c.set("ui.rows", ConfigValue::I64(3)).unwrap();
        c.set("ui.scale", ConfigValue::F64(0.5)).unwrap();
        c.set("ui.title", ConfigValue::Str("Title".into())).unwrap();
        c.set(
            "ui.list",
            ConfigValue::StrList(vec!["a".into(), "b".into()]),
        )
        .unwrap();
        assert!(c.get_bool("ui.enabled", Some(false)).unwrap());
        assert_eq!(c.get_i64("ui.rows", None).unwrap(), 3);
        assert_eq!(c.get_f64("ui.scale", None).unwrap(), 0.5);
        assert_eq!(c.get_str("ui.title", None).unwrap(), "Title");
        assert_eq!(
            c.get_str_list("ui.list", None).unwrap(),
            &["a".to_owned(), "b".to_owned()]
        );
        assert_eq!(c.get_i64("missing", Some(5)).unwrap(), 5);
        assert_eq!(
            c.get_bool("missing", None),
            Err(ConfigError::Missing("missing".into()))
        );
        assert!(matches!(
            c.get_f64("ui.rows", Some(2.0)),
            Err(ConfigError::Mismatch { .. })
        ));
    }
    #[test]
    fn config_validation_and_prefix_collision() {
        let mut c = SimpleConfig::new();
        c.set("group.value", ConfigValue::I64(1)).unwrap();
        assert!(matches!(
            c.set("group", ConfigValue::Bool(true)),
            Err(ConfigError::PrefixConflict { .. })
        ));
        assert!(matches!(
            c.set("group.value.more", ConfigValue::I64(1)),
            Err(ConfigError::PrefixConflict { .. })
        ));
        assert!(matches!(
            c.set("bad..path", ConfigValue::Bool(true)),
            Err(ConfigError::InvalidPath(_))
        ));
        assert!(matches!(
            c.set("scale", ConfigValue::F64(f64::NAN)),
            Err(ConfigError::NonFinite(_))
        ));
        assert!(matches!(
            c.get_f64("scale", Some(f64::INFINITY)),
            Err(ConfigError::NonFinite(_))
        ));
        assert_eq!(c.get_i64("group.value", None).unwrap(), 1);
    }
    #[test]
    fn invalid_text_metadata_and_limits_do_not_execute() {
        let invalid =
            TextComponent::literal("a").click(ClickAction::OpenUrl("file:///tmp/test".into()));
        assert_eq!(invalid.rendered_spans(), Err(TextError::InvalidMetadata));
        let invalid = TextComponent::literal("a").color(NamedColor::Hex(0x1000000));
        assert_eq!(invalid.rendered_spans(), Err(TextError::InvalidHexColor));
        assert!(matches!(
            parse_legacy_text_checked(&"a".repeat(MAX_CHAT_BYTES + 1), '&'),
            Err(TextError::Limit)
        ));
        let command = TextComponent::literal("a").click(ClickAction::RunCommand("/test".into()));
        assert_eq!(
            command.rendered_spans().unwrap()[0].click,
            Some(ClickAction::RunCommand("/test".into()))
        );
    }
}
