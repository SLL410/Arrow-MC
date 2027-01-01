//! Single engine delivery surface; ordered outbound, initial Play, chunks, drops and corrections.

mod initial;
pub(in crate::engine) mod container;
mod chunks;
mod drops;
mod correction;
mod outbound;

pub(super) use initial::{inventory_content, game_mode_id, wire_pos, position_packet};
pub(super) use chunks::{chunk_of, within_view, ChunkView};
pub(super) use drops::{DropVisibility, DropWireOwners};
pub(super) use correction::MiningCorrection;
pub(super) use outbound::{critical, DeliveryObservations};

use arrow_protocol::ProtocolError;
use crate::features::inventory::ItemWireError;
use crate::features::mining::MiningPublishError;
use crate::publish::PublishError;
use thiserror::Error;

#[derive(Debug, Error)]
pub(super) enum WireError {
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    #[error(transparent)]
    Item(#[from] ItemWireError),
    #[error(transparent)]
    Publish(#[from] PublishError),
    #[error(transparent)]
    Mining(#[from] MiningPublishError),
    #[error("current owner wire state is unavailable: {0}")]
    Unavailable(&'static str),
}
