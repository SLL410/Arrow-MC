//! Startup restore and ordered shutdown boundaries.

use std::time::Duration;

use crate::persist::{
    DropSaveRecord, PersistCommand, PersistEvent, PersistHandle, PersistKey, PersistRecord,
    ShutdownReport, WorldStorageKey,
};

use super::super::{ArrowEngine, EngineRunError, EngineStopReport, startup::StartupError};
use super::{PersistQueueError, PersistenceQueue};

/// This is the existing accepted-command/completion boundary, not an
/// invented persistence API. It runs at startup only, before live ticks.
pub(in crate::engine) async fn load_startup_drops(
    persist: &mut PersistHandle,
    world: &WorldStorageKey,
    timeout: Duration,
) -> Result<Option<DropSaveRecord>, StartupError> {
    let expected = PersistKey::Drops {
        world: world.clone(),
    };
    persist.try_submit(PersistCommand::Load(expected.clone()))?;
    tokio::time::timeout(timeout, async {
        loop {
            match persist.poll_event()? {
                Some(PersistEvent::Loaded { key, record }) if key == expected => {
                    return match record {
                        Some(PersistRecord::Drops(record)) => Ok(Some(record)),
                        None => Ok(None),
                        _ => Err(StartupError::UnexpectedRestoreEvent),
                    };
                }
                Some(PersistEvent::Failed { error, .. }) => return Err(error.into()),
                Some(_) => return Err(StartupError::UnexpectedRestoreEvent),
                None => tokio::time::sleep(Duration::from_millis(1)).await,
            }
        }
    })
    .await
    .map_err(|_| StartupError::RestoreTimeout)?
}

impl PersistenceQueue {
    /// Only the tick owner polls actual completed commands. The caller must
    /// route loads (including failures) and retain/report actual save failures.
    pub(in crate::engine) fn shutdown_and_drain(
        &mut self,
        timeout: Duration,
    ) -> Result<ShutdownReport, PersistQueueError> {
        // The engine has already drained all non-isolated commands. Retained
        // isolated snapshots are never submitted here and prevent a clean
        // engine stop report, but accepted safe commands still drain.
        self.handle.shutdown_and_drain(timeout).map_err(Into::into)
    }
}

impl ArrowEngine {
    /// Stop all live admission. Cursor return and the exact final durable
    /// snapshots precede player removal; then drain both queues.
    pub async fn shutdown(mut self) -> Result<EngineStopReport, EngineRunError> {
        drop(self.listener.take());
        self.connections.close_all();
        let closed_unsent_frames = self.connections.closed_unsent_frames;
        let timeout = Duration::from_millis(self.config.runtime.stop_timeout_ms);
        let deadline = tokio::time::Instant::now() + timeout;
        // R20/D025: isolated owners remain quarantined, but never cut off
        // another player's or chunk's final durable save.
        loop {
            self.finish_closing()?;
            self.dispatch_receipts()?;
            self.persist_dispatch(self.next_tick, true)?;
            while let Some(event) = self
                .persistence
                .poll_event()
                .map_err(|error| EngineRunError::InvariantFault(error.to_string()))?
            {
                self.persistence
                    .observe_save_completion(&event)
                    .map_err(|error| EngineRunError::InvariantFault(error.to_string()))?;
                if let PersistEvent::Failed { error, .. } = &event {
                    tracing::error!(%error, "shutdown persistence completion failed; retained save retry owner");
                }
            }
            if self
                .connections
                .closing_nonisolated_count(&self.post_commit)
                == 0
                && !self
                    .persistence
                    .has_nonisolated_work(&self.connections.ids, &self.post_commit)
                && self.post_commit.pending_nonisolated_dirty() == 0
                && self.post_commit.pending_packet_hints() == 0
                && self.post_commit.pending_neighbors() == 0
                && (!self.persistence.arw_only()
                    || !self.post_commit.isolated_transactions().is_empty()
                    || self.post_commit.reservation_faults() != 0
                    || !self
                        .persistence
                        .queue_shutdown_compaction()
                        .map_err(|error| EngineRunError::InvariantFault(error.to_string()))?)
            {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(EngineRunError::InvariantFault(
                    "shutdown non-isolated work did not drain before deadline".into(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let isolated = !self.post_commit.isolated_transactions().is_empty()
            || self.post_commit.reservation_faults() != 0;
        let unresolved =
            !self.persistence.failed.is_empty() || self.persistence.dirty_key_count() != 0;
        tracing::debug!(
            retryable_failures = self.persistence.retryable_failures(),
            "observed save retry failures"
        );
        let critical_overflows = self.inbox.metrics().critical_overflows;
        let snapshot_overflows = self.sdk.snapshot_metrics().overflow_failures;
        let sdk_command_overflows = self.sdk_command_overflows;
        for plugin in self.sdk.shutdown() {
            if let Err(error) = plugin.state {
                self.sdk_callback_faults = self.sdk_callback_faults.saturating_add(1);
                tracing::warn!(plugin = %plugin.plugin_id, %error, "isolated plugin export failure");
            }
            if let Err(error) = plugin.disable {
                self.sdk_callback_faults = self.sdk_callback_faults.saturating_add(1);
                tracing::warn!(plugin = %plugin.plugin_id, %error, "isolated plugin disable failure");
            }
        }
        let sdk_callback_faults = self.sdk_callback_faults;
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let persistence = self
            .persistence
            .shutdown_and_drain(remaining)
            .map_err(|error| EngineRunError::InvariantFault(error.to_string()))?;
        if isolated || unresolved {
            return Err(EngineRunError::InvariantFault("non-isolated owner saves drained; unresolved isolated or failed owner work retained".into()));
        }
        Ok(EngineStopReport {
            persistence,
            critical_overflows,
            snapshot_overflows,
            sdk_command_overflows,
            sdk_callback_faults,
            closed_unsent_frames,
        })
    }
}
