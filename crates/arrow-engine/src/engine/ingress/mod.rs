//! Connection lifecycle ownership and ingress submodules.

mod lifecycle;
mod play;

pub(super) use play::{CursorReturn, CursorReturnError, return_cursor_before_final_save};

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::SocketAddr;
use std::num::NonZeroU64;
use std::sync::Arc;

use arrow_game::types::{ConnGen, PlayerId, WorldRev};
use arrow_protocol::{TaggedPacket, packets::config::ClientInformation};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::net::{ConnDeliveryCounter, ConnId, ConnectionIo, LoginDecision};
use crate::official::OfficialData;
use crate::publish::{OutboundFrame, Recipient};

use super::connections::{AdmissionIds, AdmittedSession, OfflineLoginRequest};
use super::packets::ActionSequences;

pub(super) struct PendingLogin {
    request: OfflineLoginRequest,
    respond: oneshot::Sender<LoginDecision>,
}

pub(super) enum LifecyclePhase {
    Negotiating,
    Loading(PendingLogin),
    Admitted(AdmittedSession),
    LoginComplete(AdmittedSession),
    ConfigComplete {
        session: AdmittedSession,
        information: Option<ClientInformation>,
        initial_teleport: Option<i32>,
    },
    Ready(AdmittedSession),
    Closing,
}

impl LifecyclePhase {
    pub(super) fn session(&self) -> Option<&AdmittedSession> {
        match self {
            Self::Admitted(session)
            | Self::LoginComplete(session)
            | Self::Ready(session)
            | Self::ConfigComplete { session, .. } => Some(session),
            _ => None,
        }
    }
}

pub(super) struct ConnectionEntry {
    peer: SocketAddr,
    pub(super) delivery: Arc<ConnDeliveryCounter>,
    pub(super) compression: Option<usize>,
    pub(super) phase: LifecyclePhase,
}

/// One immutable initial-Play encoding profile for the lifetime of this
/// connection owner. Every cached byte depends only on this key.
pub(super) struct InitialPlayCache {
    pub(super) world_seed: i64,
    pub(super) view_distance: u8,
    pub(super) compression: Option<usize>,
    pub(super) hashed_seed: i64,
    pub(super) radius: TaggedPacket,
    pub(super) game_event: TaggedPacket,
    pub(super) chunk_batch_start: TaggedPacket,
}

pub(super) type AllChunksIdleProof = (NonZeroU64, WorldRev, u64, u64, u64, u8, usize);

/// Sole owner of actual connection endpoints, active identity mapping, and
/// pending disk-load correlation. No gameplay/player fields are duplicated.
/// ConfigComplete is deliberately not Ready: actual initial wire publication
/// must happen before the game ingress can service that connection.
pub(super) struct ConnectionLifecycle {
    pub(super) movement_dispatch: crate::tick::MovementDispatch,
    pub(super) entries: BTreeMap<ConnId, ConnectionEntry>,
    /// Exact phase index: ConfigComplete with no installed initial teleport.
    /// Dirty center chunks retain membership until the next delivery attempt.
    pub(super) initial_eligible: BTreeSet<ConnId>,
    pub(super) endpoints: BTreeMap<ConnId, ConnectionIo>,
    pub(super) active_by_player: BTreeMap<PlayerId, ConnId>,
    /// Every retained frame's logical bytes are charged to its exact
    /// ConnectionIo until transferred or this generation is disconnected.
    pub(super) pending_frames: BTreeMap<ConnId, VecDeque<OutboundFrame>>,
    pub(super) mining_acks: BTreeMap<ConnId, (Recipient, i32)>,
    /// Last completely queued player inventory image; not a gameplay owner.
    pub(super) inventory_baselines: BTreeMap<ConnId, super::connections::InventoryBaseline>,
    pub(super) block_corrections:
        BTreeMap<(PlayerId, ConnGen, arrow_game::types::BlockPos), arrow_game::types::BlockStateId>,
    pub(super) chunk_views: BTreeMap<(PlayerId, ConnGen), super::delivery::ChunkView>,
    ready_topology_rev: u64,
    ready_topology_wrapped: bool,
    pub(super) all_chunks_idle_proof: Option<AllChunksIdleProof>,
    pub(super) chunk_batch_feedback_rev: u64,
    chunk_feedback_wrapped: bool,
    pub(super) initial_play_cache: Option<InitialPlayCache>,
    menus: crate::features::inventory::menu::ContainerMenuTracker,
    load_by_uuid: BTreeMap<Uuid, ConnId>,
    closing: VecDeque<AdmittedSession>,
    closing_scheduled: BTreeMap<(PlayerId, ConnGen), u64>,
    pub(super) ids: AdmissionIds,
    pub(super) closed_input_packets: u64,
    pub(super) closed_unsent_frames: usize,
    pub(super) abnormal_disconnects: u64,
    pub(super) unloaded_block_hints_discarded: u64,
    pub(super) unloaded_chunk_hints_discarded: u64,
    pub(super) chunk_encode_isolations: u64,
    pub(super) entity_isolations: u64,
}

/// The closing owner supplies the same per-player sequence authority as
/// packet ingress. A final-save transaction never consumes another player's
/// RNG; build a fresh local stream for the actual session.
struct ClosingSaveContext<'a, H> {
    official: &'a OfficialData,
    dispatcher: &'a mut crate::flow::PostCommitDispatcher,
    hooks: &'a mut H,
    action_sequences: &'a mut ActionSequences,
    world_seed: i64,
    tick: u64,
}

impl ConnectionLifecycle {
    pub(in crate::engine) fn ready_topology_rev(&self) -> u64 {
        self.ready_topology_rev
    }
    pub(in crate::engine) fn ready_topology_valid(&self) -> bool {
        !self.ready_topology_wrapped
    }
    pub(in crate::engine) fn chunk_fences_valid(&self) -> bool {
        self.ready_topology_valid() && !self.chunk_feedback_wrapped
    }

    pub(in crate::engine) fn bump_ready_topology(&mut self) {
        self.ready_topology_rev = self.ready_topology_rev.wrapping_add(1);
        self.ready_topology_wrapped |= self.ready_topology_rev == 0;
        self.all_chunks_idle_proof = None;
    }

    pub(in crate::engine) fn bump_chunk_feedback(&mut self) {
        self.chunk_batch_feedback_rev = self.chunk_batch_feedback_rev.wrapping_add(1);
        self.chunk_feedback_wrapped |= self.chunk_batch_feedback_rev == 0;
        self.all_chunks_idle_proof = None;
    }

    pub(in crate::engine) fn menus(
        &self,
    ) -> &crate::features::inventory::menu::ContainerMenuTracker {
        &self.menus
    }

    /// Exact registered identity even when the socket is no longer usable.
    pub(in crate::engine) fn menu_owner_conn(
        &self,
        player: PlayerId,
        generation: ConnGen,
    ) -> Option<ConnId> {
        let &conn = self.active_by_player.get(&player)?;
        let session = self.entries.get(&conn)?.phase.session()?;
        (session.player == player && session.generation == generation).then_some(conn)
    }

    pub(in crate::engine) fn fence_scheduled_final_save(
        &mut self,
        player: PlayerId,
        generation: ConnGen,
        ticket: u64,
    ) {
        self.closing_scheduled.insert((player, generation), ticket);
    }

    pub(in crate::engine) fn menus_mut(
        &mut self,
    ) -> &mut crate::features::inventory::menu::ContainerMenuTracker {
        &mut self.menus
    }
}
