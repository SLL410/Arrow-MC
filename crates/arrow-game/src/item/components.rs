use crate::types::EnchantId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Keep the exact incoming spelling, including unknown and malformed keys.
/// Validity is independent of registration in the official item registry.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ResourceKey(String);

impl ResourceKey {
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_valid(&self) -> bool {
        fn namespace_byte(b: u8) -> bool {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        }
        let (namespace, path) = self.0.split_once(':').unwrap_or(("minecraft", &self.0));
        !namespace.is_empty()
            && namespace.bytes().all(namespace_byte)
            && !path.is_empty()
            && path.bytes().all(|b| namespace_byte(b) || b == b'/')
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextComponent {
    Plain(String),
    Json(Value),
}

/// Inherit uses the official prototype, Add replaces it, Remove suppresses it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ComponentPatchEntry<T> {
    #[default]
    Inherit,
    Add(T),
    Remove,
}

impl<T: Clone> ComponentPatchEntry<T> {
    fn merge_explicit(&mut self, patch: &Self) {
        if !matches!(patch, Self::Inherit) {
            *self = patch.clone();
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnchantmentLevels(pub BTreeMap<EnchantId, u16>);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemComponents {
    pub damage: ComponentPatchEntry<u32>,
    pub max_damage: ComponentPatchEntry<u32>,
    pub unbreakable: ComponentPatchEntry<bool>,
    pub custom_name: ComponentPatchEntry<TextComponent>,
    pub enchantments: ComponentPatchEntry<EnchantmentLevels>,
    /// Components not understood by this SDK subset, including full raw JSON.
    /// Legacy custom_data.damage is preserved here but is never durability input.
    pub unknown_raw: BTreeMap<String, Value>,
}

impl ItemComponents {
    /// A partial SDK update is not a replacement of the native item. Inherit is
    /// absent in a partial update; Remove explicitly suppresses a component.
    pub fn merge_sdk_patch(&mut self, patch: &Self) {
        self.damage.merge_explicit(&patch.damage);
        self.max_damage.merge_explicit(&patch.max_damage);
        self.unbreakable.merge_explicit(&patch.unbreakable);
        self.custom_name.merge_explicit(&patch.custom_name);
        self.enchantments.merge_explicit(&patch.enchantments);
        self.unknown_raw.extend(patch.unknown_raw.clone());
    }
}
