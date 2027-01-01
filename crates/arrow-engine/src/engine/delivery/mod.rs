//! Single engine delivery surface; ordered outbound, initial Play, chunks, drops and corrections.

mod chunks;
pub(in crate::engine) mod container;
mod correction;
mod drops;
mod initial;
mod outbound;

pub(super) use chunks::{ChunkView, chunk_of, within_view};
pub(super) use correction::MiningCorrection;
pub(super) use drops::{DropVisibility, DropWireOwners};
pub(super) use initial::{game_mode_id, inventory_content, position_packet, wire_pos};
pub(super) use outbound::{DeliveryObservations, critical};

use crate::features::inventory::ItemWireError;
use crate::features::mining::MiningPublishError;
use crate::publish::PublishError;
use arrow_protocol::ProtocolError;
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
