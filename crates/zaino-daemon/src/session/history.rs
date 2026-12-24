//! The event log of a Session is read from disk each time it is needed.
//! The Daemon does not keep events in memory.

use std::sync::Arc;

use tokio::sync::MutexGuard;
use zaino_harness::Harness;
use zaino_protocol::{SessionDto, SessionEventEnvelope, SessionEventKind, SessionStateKind};

use super::store::SessionDiskStore;
use super::{SessionEntry, SessionError, SessionManager, SessionRecord, progress};

/// What the Daemon keeps about the log of one Session.
#[derive(Default)]
pub(super) struct History {
    /// The log has been read once, so the metadata agrees with it.
    applied: bool,
    /// The log contains a prompt. Only meaningful after `applied`.
    prompted: bool,
    /// Why the log cannot be read. Cleared by the next successful read.
    damage: Option<String>,
    /// Events that could not be appended. A replay must not have a gap.
    unsaved: Vec<SessionEventEnvelope>,
}

impl History {
    /// A new Session has no log to read.
    pub(super) fn new_session() -> Self {
        Self {
            applied: true,
            ..Self::default()
        }
    }

    pub(super) fn prompted(&self) -> bool {
        self.prompted
    }

    pub(super) fn damage(&self) -> Option<&str> {
        self.damage.as_deref()
    }

    /// Appends one event. A damaged log stays as it is.
    pub(super) fn record(&mut self, store: &SessionDiskStore, envelope: &SessionEventEnvelope) {
        self.prompted |= matches!(envelope.event, SessionEventKind::PromptSubmitted { .. });
        if self.damage.is_some() {
            self.unsaved.push(envelope.clone());
        } else if let Err(err) = store.append_event(&envelope.session_id, envelope) {
            tracing::warn!(session_id = %envelope.session_id, error = %err, "failed to append session event");
            self.unsaved.push(envelope.clone());
        }
    }
}

impl SessionRecord {
    /// The metadata a Client sees. A damaged log shows as an error and is not saved.
    pub(super) fn presented(&self) -> SessionDto {
        let mut dto = self.dto.clone();
        if let Some(damage) = self.history.damage() {
            dto.state = SessionStateKind::Error;
            dto.error = Some(damage.to_owned());
        }
        dto
    }

    /// Checks one read of the log. The first good one brings the metadata up to date.
    pub(super) fn apply_log(
        &mut self,
        read: std::io::Result<Vec<SessionEventEnvelope>>,
        harness: Option<Harness>,
    ) -> Option<Vec<SessionEventEnvelope>> {
        let mut events = match read {
            Ok(events) => events,
            Err(err) => {
                tracing::warn!(session_id = %self.dto.id, error = %err, "cannot read session event log");
                self.history.damage = Some(format!(
                    "The history of this Session is damaged: {err}. The file events.jsonl was not changed."
                ));
                return None;
            }
        };
        self.history.damage = None;
        events.extend(self.history.unsaved.iter().cloned());
        events.sort_by_key(|event| event.seq);
        if !self.history.applied {
            self.history.applied = true;
            self.recover(&events, harness);
        }
        Some(events)
    }

    /// Old logs can contain only raw ACP updates. Replay them without emitting new events.
    fn recover(&mut self, events: &[SessionEventEnvelope], harness: Option<Harness>) {
        for envelope in events {
            match &envelope.event {
                SessionEventKind::PromptSubmitted { .. } => self.history.prompted = true,
                SessionEventKind::AgentUpdate { update } => {
                    let mut update = update.clone();
                    if let Some(harness) = harness {
                        harness.normalize_acp_update(&mut update);
                    }
                    progress::reduce(
                        &mut self.dto.progress,
                        &SessionEventKind::AgentUpdate { update },
                    );
                }
                _ => {}
            }
        }

        // Recover a selection event written before its metadata snapshot.
        for event in events
            .iter()
            .rev()
            .take_while(|event| event.seq > self.dto.latest_seq)
        {
            if let SessionEventKind::ModelModeChanged { model, mode } = &event.event {
                self.dto.model.clone_from(model);
                self.dto.mode.clone_from(mode);
                for selection in [&mut self.dto.model, &mut self.dto.mode]
                    .into_iter()
                    .flatten()
                {
                    selection.available.clear();
                }
                break;
            }
        }

        self.dto.latest_seq = events.last().map_or(0, |event| event.seq);
    }
}

impl SessionManager {
    pub(super) fn config_harness(&self, harness: &str) -> Option<Harness> {
        self.harnesses
            .resolve(harness)
            .and_then(|adapter| adapter.config_harness())
    }

    /// Reads the events of a locked Session. The lock keeps appends out.
    pub(super) async fn events(
        &self,
        record: &mut SessionRecord,
    ) -> Result<Vec<SessionEventEnvelope>, SessionError> {
        let store = Arc::new(record.store.clone());
        let id = record.dto.id.clone();
        let read = tokio::task::spawn_blocking(move || store.read_events(&id))
            .await
            .unwrap_or_else(|error| Err(std::io::Error::other(error)));
        let harness = self.config_harness(&record.dto.harness);
        record
            .apply_log(read, harness)
            .ok_or_else(|| SessionError::DamagedHistory {
                id: record.dto.id.clone(),
                detail: record.history.damage().unwrap_or_default().to_owned(),
            })
    }

    /// Locks a Session for `session.list` and `session.get`. They show the Step,
    /// which only the log has. So the first request reads the log of an open
    /// Session. It does not read an archived one, or try a damaged one again.
    pub(super) async fn listed<'a>(
        &self,
        entry: &'a SessionEntry,
    ) -> MutexGuard<'a, SessionRecord> {
        let mut record = entry.record.lock().await;
        if !record.dto.archived && !record.history.applied && record.history.damage.is_none() {
            drop(self.events(&mut record).await);
        }
        record
    }

    /// Locks a Session after its log was read once. A damaged log is tried again.
    pub(super) async fn load<'a>(&self, entry: &'a SessionEntry) -> MutexGuard<'a, SessionRecord> {
        let mut record = entry.record.lock().await;
        if !record.history.applied || record.history.damage.is_some() {
            // The damage stays on the record for the caller to show.
            drop(self.events(&mut record).await);
        }
        record
    }

    /// Like [`Self::load`], for an operation that appends events.
    pub(super) async fn loaded<'a>(
        &self,
        entry: &'a SessionEntry,
    ) -> Result<MutexGuard<'a, SessionRecord>, SessionError> {
        let record = self.load(entry).await;
        match record.history.damage() {
            Some(damage) => Err(SessionError::DamagedHistory {
                id: record.dto.id.clone(),
                detail: damage.to_owned(),
            }),
            None => Ok(record),
        }
    }
}
