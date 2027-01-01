//! The event log of a Session is read from disk each time it is needed.
//! The Daemon does not keep events in memory.
//!
//! Events that arrive together are staged and then committed: one append to the
//! log, the metadata if the log cannot restore it, and then the notifications.
//! So a Client never receives an event that a killed Daemon can lose.

use std::collections::HashSet;
use std::sync::Arc;

use tokio::sync::MutexGuard;
use zaino_protocol::{
    JsonRpcNotification, PromptId, SessionDto, SessionEventEnvelope, SessionEventKind,
    SessionStateKind,
};

use super::store::{EventLog, SessionDiskStore};
use super::{SessionEntry, SessionError, SessionManager, SessionRecord, progress};
use crate::notify::Notifier;

#[derive(Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Due {
    #[default]
    Nothing,
    /// A state changed, so the metadata is written.
    Metadata,
    /// A turn ended, so the log is synced too.
    MetadataAndSync,
}

/// What still has to reach the disk and the Clients for one Session.
#[derive(Default)]
pub(super) struct Writes {
    /// Set while several events are staged for one commit.
    pub(super) holding: bool,
    /// Sent after the append.
    pub(super) outbox: Vec<JsonRpcNotification>,
    /// What the next commit must do, apart from the append.
    due: Due,
    /// The log has events that the metadata file does not count yet.
    meta_stale: bool,
    /// The last written metadata, without the values that the log restores.
    saved_meta: Option<Vec<u8>>,
    /// The last announced list entry, without the values that each event changes.
    listed: Option<Vec<u8>>,
}

impl Writes {
    /// Forgets what is on disk, after a write that did not go through the record.
    pub(super) fn forget_saved_meta(&mut self) {
        self.saved_meta = None;
    }
}

/// What the Daemon keeps about the log of one Session.
#[derive(Default)]
pub(super) struct History {
    /// The log has been read once, so the metadata agrees with it.
    applied: bool,
    /// The log contains a prompt. Only meaningful after `applied`.
    prompted: bool,
    /// Client prompt IDs already recorded in this Session's log.
    prompt_ids: HashSet<PromptId>,
    /// Why the log cannot be read. Cleared by the next successful read.
    damage: Option<String>,
    /// Why `meta.json` cannot be read. The metadata is never written then.
    meta_damage: Option<String>,
    /// Events that are not in the log: staged, or their append failed.
    /// A replay must not have a gap.
    unsaved: Vec<SessionEventEnvelope>,
    /// `unsaved` as log lines, in the same order.
    lines: String,
    /// Open while the Session is live.
    log: Option<EventLog>,
}

impl History {
    /// A new Session has no log to read.
    pub(super) fn new_session() -> Self {
        Self {
            applied: true,
            ..Self::default()
        }
    }

    /// A Session whose `meta.json` is damaged. The event log is not read,
    /// and the metadata is never written.
    pub(super) fn damaged_meta(detail: String) -> Self {
        Self {
            applied: true,
            damage: Some(detail.clone()),
            meta_damage: Some(detail),
            ..Self::default()
        }
    }

    pub(super) fn prompted(&self) -> bool {
        self.prompted
    }

    pub(super) fn seen_prompt_id(&self, id: &PromptId) -> bool {
        self.prompt_ids.contains(id)
    }

    pub(super) fn damage(&self) -> Option<&str> {
        self.damage.as_deref()
    }

    pub(super) fn meta_damage(&self) -> Option<&str> {
        self.meta_damage.as_deref()
    }

    fn stage(&mut self, envelope: SessionEventEnvelope) {
        if let SessionEventKind::PromptSubmitted { prompt_id, .. } = &envelope.event {
            self.prompted = true;
            if let Some(id) = prompt_id {
                self.prompt_ids.insert(id.clone());
            }
        }
        match serde_json::to_string(&envelope) {
            Ok(line) => {
                self.lines.push_str(&line);
                self.lines.push('\n');
            }
            Err(err) => {
                tracing::warn!(session_id = %envelope.session_id, error = %err, "failed to encode session event");
            }
        }
        self.unsaved.push(envelope);
    }

    /// Appends all staged events. A damaged log stays as it is.
    /// A failed append keeps them for the next one.
    fn write(&mut self, store: &SessionDiskStore, session_id: &str) {
        if self.damage.is_some() || self.lines.is_empty() {
            return;
        }
        let opened = match self.log.take() {
            Some(log) => Ok(log),
            None => store.open_log(session_id),
        };
        let appended = opened.and_then(|mut log| {
            log.append(self.lines.as_bytes())?;
            Ok(log)
        });
        match appended {
            Ok(log) => {
                self.log = Some(log);
                self.lines = String::new();
                self.unsaved = Vec::new();
            }
            Err(err) => {
                tracing::warn!(%session_id, error = %err, "failed to append session event");
            }
        }
    }

    fn sync(&mut self, session_id: &str) {
        if let Some(log) = &mut self.log
            && let Err(err) = log.sync()
        {
            tracing::warn!(%session_id, error = %err, "failed to sync session event log");
        }
    }

    fn close(&mut self, session_id: &str) {
        self.sync(session_id);
        self.log = None;
    }
}

impl SessionRecord {
    /// Adds one event to the next commit.
    pub(super) fn stage(&mut self, envelope: SessionEventEnvelope) {
        if let SessionEventKind::StateChanged { state, .. } = &envelope.event {
            let due = match state {
                SessionStateKind::Idle | SessionStateKind::Error => Due::MetadataAndSync,
                _ => Due::Metadata,
            };
            self.writes.due = self.writes.due.max(due);
        }
        self.history.stage(envelope);
    }

    /// Appends the staged events, saves the metadata if needed, and then notifies.
    pub(super) fn commit(&mut self, notifications: &Notifier) {
        self.history.write(&self.store, &self.dto.id);
        let due = std::mem::take(&mut self.writes.due);
        if due == Due::MetadataAndSync {
            self.history.sync(&self.dto.id);
        }
        if self.acp.is_none() && self.active_turn.is_none() {
            self.history.close(&self.dto.id);
        }
        self.writes.meta_stale = true;
        let fingerprint = self.meta_fingerprint();
        if due != Due::Nothing || fingerprint.is_none() || fingerprint != self.writes.saved_meta {
            self.save_meta("failed to save session metadata");
        }
        for notification in self.writes.outbox.drain(..) {
            drop(notifications.send(notification));
        }
        self.announce(notifications);
    }

    /// Tells the Clients when `session.list` shows something new. Call it after
    /// each change that does not end in a commit.
    pub(super) fn announce(&mut self, notifications: &Notifier) {
        let mut dto = self.presented();
        // Each chunk changes these. A Client gets them with the event.
        dto.latest_seq = 0;
        dto.updated_at_ms = 0;
        let listed = serde_json::to_vec(&dto).ok();
        if listed.is_none() || listed != self.writes.listed {
            self.writes.listed = listed;
            notifications.lists_changed();
        }
    }

    /// The metadata without the values that the log restores.
    fn meta_fingerprint(&self) -> Option<Vec<u8>> {
        let mut meta = self.metadata();
        meta.dto.latest_seq = 0;
        meta.dto.updated_at_ms = 0;
        serde_json::to_vec(&meta).ok()
    }

    /// Writes `meta.json`. A failed write is tried again by the next commit.
    pub(super) fn save_meta(&mut self, failure: &str) {
        if self.history.meta_damage.is_some() {
            self.writes.meta_stale = false;
            return;
        }
        match self.store.save_meta(&self.metadata()) {
            Ok(()) => {
                self.writes.saved_meta = self.meta_fingerprint();
                self.writes.meta_stale = false;
            }
            Err(error) => {
                self.writes.saved_meta = None;
                tracing::warn!(session_id = %self.dto.id, %error, "{failure}");
            }
        }
    }

    /// Before the Daemon stops: all events and the metadata are on the disk.
    pub(super) fn flush(&mut self) {
        self.history.write(&self.store, &self.dto.id);
        self.history.close(&self.dto.id);
        if !self.history.unsaved.is_empty() {
            tracing::warn!(
                session_id = %self.dto.id,
                events = self.history.unsaved.len(),
                "session events are not in the log and are dropped"
            );
        }
        if self.writes.meta_stale {
            self.save_meta("failed to save session metadata");
        }
    }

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
    /// Only a corrupt line is damage. After another error, appends go on.
    pub(super) fn apply_log(
        &mut self,
        read: std::io::Result<Vec<SessionEventEnvelope>>,
    ) -> Result<Vec<SessionEventEnvelope>, SessionError> {
        let mut events = match read {
            Ok(events) => events,
            Err(err) => {
                tracing::warn!(session_id = %self.dto.id, error = %err, "cannot read session event log");
                let id = self.dto.id.clone();
                if err.kind() != std::io::ErrorKind::InvalidData {
                    return Err(SessionError::UnreadableHistory { id, source: err });
                }
                let detail = format!(
                    "The history of this Session is damaged: {err}. The file events.jsonl was not changed."
                );
                self.history.damage = Some(detail.clone());
                // A repair can replace the file, so the next append opens it again.
                self.history.close(&self.dto.id);
                return Err(SessionError::DamagedHistory { id, detail });
            }
        };
        self.history.damage = None;
        events.extend(self.history.unsaved.iter().cloned());
        events.sort_by_key(|event| event.seq);
        // A failed append that could not be cut can leave an event in both.
        events.dedup_by_key(|event| event.seq);
        if !self.history.applied {
            self.history.applied = true;
            self.recover(&events);
        }
        Ok(events)
    }

    /// Old logs can contain only raw ACP updates. Replay them without emitting new events.
    fn recover(&mut self, events: &[SessionEventEnvelope]) {
        for envelope in events {
            match &envelope.event {
                SessionEventKind::PromptSubmitted { prompt_id, .. } => {
                    self.history.prompted = true;
                    if let Some(id) = prompt_id {
                        self.history.prompt_ids.insert(id.clone());
                    }
                }
                SessionEventKind::AgentUpdate { update } => {
                    let mut update = update.clone();
                    if let Some(harness) = self.harness {
                        harness.normalize_acp_update(&mut update);
                    }
                    progress::reduce(
                        &mut self.dto.progress,
                        &SessionEventKind::AgentUpdate { update },
                    );
                }
                // A cancelled turn clears the Step, so the replay must apply it too.
                event @ SessionEventKind::TurnCompleted { .. } => {
                    progress::reduce(&mut self.dto.progress, event);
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
            let SessionEventKind::ModelModeChanged { model, mode } = &event.event else {
                continue;
            };
            self.dto.model.clone_from(model);
            self.dto.mode.clone_from(mode);
            for selection in [&mut self.dto.model, &mut self.dto.mode]
                .into_iter()
                .flatten()
            {
                if selection.current_name.is_none() {
                    selection.current_name = selection
                        .available
                        .iter()
                        .find(|option| option.id == selection.current_id)
                        .map(|option| option.name.clone());
                }
                selection.available.clear();
            }
            let harness = self.harness;
            if let Some(mode) = self.dto.mode.as_mut() {
                super::selections::normalize_mode_selection(harness, mode);
            }
            break;
        }

        self.dto.latest_seq = events.last().map_or(0, |event| event.seq);
        if let Some(last) = events.last() {
            self.dto.updated_at_ms = self.dto.updated_at_ms.max(last.timestamp_ms);
        }
    }
}

impl SessionManager {
    /// Reads the events of a locked Session. The lock keeps appends out.
    pub(super) async fn events(
        &self,
        record: &mut SessionRecord,
    ) -> Result<Vec<SessionEventEnvelope>, SessionError> {
        if let Some(detail) = record.history.meta_damage() {
            return Err(SessionError::DamagedHistory {
                id: record.dto.id.clone(),
                detail: detail.to_owned(),
            });
        }
        let store = Arc::new(record.store.clone());
        let id = record.dto.id.clone();
        let read = tokio::task::spawn_blocking(move || store.read_events(&id))
            .await
            .unwrap_or_else(|error| Err(std::io::Error::other(error)));
        let damaged = record.history.damage.is_some();
        let events = record.apply_log(read);
        // Damage shows as an error state, and a repair takes it away.
        if damaged != record.history.damage.is_some() {
            record.announce(&self.notifications);
        }
        events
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
            // A caller that needs the events reads again and gets other errors.
            drop(self.events(&mut record).await);
        }
        record
    }

    /// Like [`Self::load`], for an operation that appends events.
    pub(super) async fn loaded<'a>(
        &self,
        entry: &'a SessionEntry,
    ) -> Result<MutexGuard<'a, SessionRecord>, SessionError> {
        let mut record = entry.record.lock().await;
        // Without one good read, `latest_seq` can be behind the log.
        if !record.history.applied || record.history.damage.is_some() {
            self.events(&mut record).await?;
        }
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use zaino_protocol::NOTIFY_SESSION_EVENT;

    use super::*;
    use crate::session::store::SYNCS;
    use crate::session::{ActiveTurn, PendingPermissions, record_and_emit, set_state};

    /// A Session in a turn, as far as its writes need one.
    fn record(dir: &std::path::Path) -> anyhow::Result<SessionRecord> {
        let meta: super::super::PersistedSessionMeta = serde_json::from_value(serde_json::json!({
            "cwd": dir,
            "agent_session_id": null,
            "supports_load_session": false,
            "dto": {"id":"sess-1", "workspace_id":"ws-1", "harness":"fake", "state":"running",
                "latest_seq":0, "created_at_ms":1, "updated_at_ms":1},
        }))?;
        Ok(SessionRecord {
            login_mode: zaino_harness::LoginMode::Private,
            harness: None,
            authorization: None,
            orchestration: false,
            parent_id: None,
            unattended: None,
            restore_mode: None,
            pending_results: std::collections::VecDeque::new(),
            dto: meta.dto,
            cwd: meta.cwd,
            agent_session_id: None,
            supports_load_session: false,
            effective_config: None,
            applied_policies: Vec::new(),
            history: History::new_session(),
            writes: Writes::default(),
            queue: std::collections::VecDeque::new(),
            active_turn: Some(ActiveTurn::default()),
            pending_permissions: PendingPermissions::default(),
            acp: None,
            relay: None,
            config_options: std::collections::HashMap::new(),
            selection_reports: std::collections::HashMap::new(),
            observed: None,
            gh_writes: crate::session::gh_write::Tracker::default(),
            archiving: false,
            store: SessionDiskStore::new(dir),
        })
    }

    fn chunk(record: &mut SessionRecord, notifications: &Notifier) {
        record_and_emit(
            record,
            notifications,
            SessionEventKind::AgentMessageChunk {
                text: "word".to_owned(),
            },
        );
    }

    #[test]
    fn the_log_is_synced_at_the_end_of_a_turn_and_not_per_chunk() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let notifications = Notifier::default();
        let mut record = record(dir.path())?;
        let before = SYNCS.get();
        for _ in 0..100 {
            chunk(&mut record, &notifications);
        }
        assert_eq!(SYNCS.get(), before);
        set_state(
            &mut record,
            &notifications,
            SessionStateKind::Idle,
            None,
            None,
        );
        assert_eq!(SYNCS.get(), before + 1);
        Ok(())
    }

    #[test]
    fn a_failed_read_that_is_not_damage_keeps_appends_open() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let notifications = Notifier::default();
        let mut record = record(dir.path())?;
        chunk(&mut record, &notifications);

        let read = Err(std::io::Error::other("too many open files"));
        assert!(matches!(
            record.apply_log(read),
            Err(SessionError::UnreadableHistory { .. })
        ));
        assert_eq!(record.history.damage(), None);

        chunk(&mut record, &notifications);
        let stored = record.store.read_events("sess-1")?;
        assert_eq!(stored.iter().map(|e| e.seq).collect::<Vec<_>>(), [1, 2]);
        Ok(())
    }

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "Test makes the Session log path unwritable by moving it aside"
    )]
    fn a_failed_append_loses_no_event_and_the_next_one_writes_all() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let notifications = Notifier::default();
        let mut client = notifications.subscribe();
        let mut record = record(dir.path())?;
        let log = dir.path().join("sessions/sess-1/events.jsonl");
        chunk(&mut record, &notifications);
        let first = fs::read(&log)?;

        // The log cannot be written for a while.
        record.history.close("sess-1");
        let aside = log.with_extension("aside");
        fs::rename(&log, &aside)?;
        fs::create_dir(&log)?;
        chunk(&mut record, &notifications);
        // The Client still gets the event, and a replay has it.
        let mut events = std::iter::from_fn(|| client.try_recv().ok())
            .filter(|notification| notification.method == NOTIFY_SESSION_EVENT);
        for seq in [1, 2] {
            let event = events.next();
            assert_eq!(
                event.and_then(|event| Some(event.params.as_ref()?["seq"].clone())),
                Some(seq.into())
            );
        }
        fs::remove_dir(&log)?;
        fs::rename(&aside, &log)?;
        assert_eq!(fs::read(&log)?, first);
        let replay = record.apply_log(record.store.read_events("sess-1"))?;
        assert_eq!(replay.iter().map(|e| e.seq).collect::<Vec<_>>(), [1, 2]);

        chunk(&mut record, &notifications);
        let stored = record.store.read_events("sess-1")?;
        assert_eq!(stored.iter().map(|e| e.seq).collect::<Vec<_>>(), [1, 2, 3]);
        assert!(fs::read(&log)?.starts_with(&first));
        Ok(())
    }
}
