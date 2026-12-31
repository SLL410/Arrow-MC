#![forbid(unsafe_code)]

//! The canonical ABI: typed operations generated from `abi/arrow_host_v1.json` and their wire form.

pub mod codec;
mod generated;

pub use codec::{
    BlockCoord, ChunkCoord, ComponentEntrySpec, DecodeError, EncodeError, EntityRef, EventReply,
    FrameBuffer, FrameHeader, FrameKind, HostCommandBatch, ItemStackSpec,
    MAX_DATA_COMPONENT_PATCH_WIRE_BYTES, NamespacedId, OpaqueBytes, ShortText, TagList, TextList,
    Vec3F64, WorldRef,
};
pub use crate::data_components::DataComponentPatch;
pub use generated::*;
