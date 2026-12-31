#![forbid(unsafe_code)]
//! Minecraft 26.3 (protocol 777) inventory, item stack, and data-component codecs.
//!
//! Structured for readability and hotpath visibility:
//! - Shared primitives & profile types: `core`, `variants_refs`, `gameplay_types`, `text_nbt`, `predicates`
//! - Wire codec hotpaths: `components` (`ItemStack`/`DataComponent`), `packets` (S2C/C2S container packets)

mod components;
mod core;
mod gameplay_types;
mod packets;
mod predicates;
mod text_nbt;
mod variants_refs;

#[cfg(test)]
mod tests;

pub use components::*;
pub use core::*;
pub use gameplay_types::*;
pub use packets::*;
pub use predicates::*;
pub use text_nbt::*;
pub use variants_refs::*;
