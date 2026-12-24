//! On-disk Session metadata (`meta.json`) and append-only event log (`events.jsonl`).

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::generate::atomic_write::write_bytes_atomic_nofollow;
use serde::{Deserialize, Serialize};
use zaino_harness::{FilePermissions, Harness};
use zaino_protocol::{SessionDto, SessionEventEnvelope, SessionEventKind, SessionStateKind};

/// Persisted metadata for a single Session stored under `<data_dir>/sessions/<id>/meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PersistedSessionMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) effective_config: Option<zaino_protocol::SessionEffectiveConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) observed: Option<zaino_protocol::TicketBinding>,
    pub(crate) dto: SessionDto,
    #[serde(default)]
    pub(crate) orchestration: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::VecDeque::is_empty")]
    pub(crate) pending_results: std::collections::VecDeque<u64>,
    pub(crate) cwd: PathBuf,
    pub(crate) agent_session_id: Option<String>,
    pub(crate) supports_load_session: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) applied_policies: Vec<String>,
}

/// Manages Session directories, `meta.json`, and `events.jsonl` in the Daemon data directory.
#[derive(Debug, Clone)]
pub(crate) struct SessionDiskStore {
    sessions_root: PathBuf,
}

impl SessionDiskStore {
    /// Creates a disk store rooted at `<data_dir>/sessions`.
    pub(crate) fn new(data_dir: &Path) -> Self {
        Self {
            sessions_root: data_dir.join("sessions"),
        }
    }

    fn session_dir(&self, session_id: &str) -> PathBuf {
        self.sessions_root.join(session_id)
    }

    pub(crate) fn config_dir(&self, session_id: &str) -> std::io::Result<PathBuf> {
        let valid = session_id
            .strip_prefix("sess-")
            .is_some_and(|seq| !seq.is_empty() && seq.bytes().all(|byte| byte.is_ascii_digit()));
        if !valid {
            return Err(std::io::Error::other("invalid persisted Session ID"));
        }
        Ok(self.session_dir(session_id).join("config"))
    }

    /// Atomically writes `meta.json` for a Session.
    pub(crate) fn save_meta(&self, meta: &PersistedSessionMeta) -> std::io::Result<()> {
        let dir = self.session_dir(&meta.dto.id);
        fs::create_dir_all(&dir)?;
        let final_path = dir.join("meta.json");
        let bytes = serde_json::to_vec_pretty(meta).map_err(std::io::Error::other)?;
        write_bytes_atomic_nofollow(&final_path, &bytes, FilePermissions::UserOnly)
    }

    /// Appends a single sequenced event line to `events.jsonl` and flushes it.
    pub(crate) fn append_event(
        &self,
        session_id: &str,
        envelope: &SessionEventEnvelope,
    ) -> std::io::Result<()> {
        let dir = self.session_dir(session_id);
        fs::create_dir_all(&dir)?;
        let log_path = dir.join("events.jsonl");
        let mut line = serde_json::to_string(envelope).map_err(std::io::Error::other)?;
        line.push('\n');
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        // The log holds Harness stderr, so only the user can read it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(log_path)?;
        // An older Daemon created logs with the default mode.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if file.metadata()?.permissions().mode() & 0o777 != 0o600 {
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
        }
        file.write_all(line.as_bytes())?;
        file.flush()?;
        Ok(())
    }

    /// Loads all persisted Sessions from disk, dropping a torn last log line if present.
    ///
    /// `harness_for` resolves the adapter Harness for a persisted Session identifier.
    /// Progress recovery normalizes old raw ACP updates through that adapter without
    /// changing the events kept in memory or the bytes on disk.
    pub(crate) fn load_all(
        &self,
        harness_for: impl Fn(&str) -> Option<Harness>,
    ) -> std::io::Result<Vec<(PersistedSessionMeta, Vec<SessionEventEnvelope>)>> {
        if !self.sessions_root.exists() {
            return Ok(Vec::new());
        }

        let mut loaded = Vec::new();
        for entry in fs::read_dir(&self.sessions_root)? {
            let entry = entry?;
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let meta_path = dir.join("meta.json");
            if !meta_path.is_file() {
                continue;
            }
            let meta_raw = fs::read_to_string(&meta_path)?;
            let mut meta: PersistedSessionMeta = serde_json::from_str(&meta_raw)
                .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;

            let events_path = dir.join("events.jsonl");
            let events = if events_path.is_file() {
                load_events_jsonl(&events_path)?
            } else {
                Vec::new()
            };

            // Old logs can contain only raw ACP updates. Replay them without emitting new events.
            if let Some(progress) = &mut meta.dto.progress {
                progress.step = None;
            }
            let harness = harness_for(&meta.dto.harness);
            for envelope in &events {
                let mut event = envelope.event.clone();
                if let (Some(harness), SessionEventKind::AgentUpdate { update }) =
                    (harness, &mut event)
                {
                    harness.normalize_acp_update(update);
                }
                super::progress::reduce(&mut meta.dto.progress, &event);
            }

            // Recover a selection event written before its metadata snapshot.
            for event in events
                .iter()
                .rev()
                .take_while(|event| event.seq > meta.dto.latest_seq)
            {
                if let SessionEventKind::ModelModeChanged { model, mode } = &event.event {
                    meta.dto.model.clone_from(model);
                    meta.dto.mode.clone_from(mode);
                    break;
                }
            }
            // The current selection is historical until a live Harness advertises choices.
            for selection in [&mut meta.dto.model, &mut meta.dto.mode]
                .into_iter()
                .flatten()
            {
                selection.available.clear();
            }

            if let Some(last) = events.last() {
                meta.dto.latest_seq = last.seq;
            } else {
                meta.dto.latest_seq = 0;
            }

            // On Daemon restart, no ACP subprocess is running yet, so active states normalize to Idle.
            if matches!(
                meta.dto.state,
                SessionStateKind::Running
                    | SessionStateKind::WaitingForReply
                    | SessionStateKind::NeedsYou
            ) {
                meta.dto.state = SessionStateKind::Idle;
            }

            loaded.push((meta, events));
        }

        Ok(loaded)
    }
}

fn load_events_jsonl(path: &Path) -> std::io::Result<Vec<SessionEventEnvelope>> {
    let raw = fs::read_to_string(path)?;
    let lines: Vec<&str> = raw.lines().filter(|line| !line.trim().is_empty()).collect();
    let total = lines.len();
    let mut events = Vec::with_capacity(total);

    for (idx, line) in lines.into_iter().enumerate() {
        let is_last = idx + 1 == total;
        match serde_json::from_str::<SessionEventEnvelope>(line) {
            Ok(ev) => events.push(ev),
            Err(err) if is_last => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "dropping torn last line in session event log"
                );
            }
            Err(err) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("corrupt event log line {}: {err}", idx + 1),
                ));
            }
        }
    }

    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn event_log_is_user_only() -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir()?;
        let store = SessionDiskStore::new(dir.path());
        let envelope = SessionEventEnvelope {
            session_id: "sess-1".to_owned(),
            seq: 1,
            timestamp_ms: 1,
            event: SessionEventKind::StateChanged {
                state: SessionStateKind::Idle,
                reason: None,
                error: None,
            },
        };
        let path = dir.path().join("sessions/sess-1/events.jsonl");
        store.append_event("sess-1", &envelope)?;
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        let before = fs::read_to_string(&path)?;
        store.append_event("sess-1", &envelope)?;
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        assert!(fs::read_to_string(&path)?.starts_with(&before));
        Ok(())
    }

    #[test]
    fn session_dto_omits_false_policy_rules_unenforced_and_meta_parses_without_it()
    -> std::io::Result<()> {
        let dto = SessionDto {
            progress: None,
            id: "sess-1".to_owned(),
            workspace_id: "ws-1".to_owned(),
            harness: "fake".to_owned(),
            lineup_id: None,
            role: Some("Default".to_owned()),
            title: None,
            model: None,
            mode: None,
            state: SessionStateKind::Idle,
            error: None,
            read_only: false,
            read_only_reason: None,
            archived: false,
            policy_rules_unenforced: false,
            latest_seq: 0,
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        let dto_json = serde_json::to_value(&dto).map_err(std::io::Error::other)?;
        assert!(
            dto_json.get("policy_rules_unenforced").is_none(),
            "false policy_rules_unenforced must be omitted: {dto_json}"
        );

        let dir = tempfile::tempdir()?;
        let store = SessionDiskStore::new(dir.path());
        let meta = PersistedSessionMeta {
            observed: None,
            effective_config: None,
            dto,
            orchestration: false,
            parent_id: None,
            pending_results: std::collections::VecDeque::new(),
            cwd: dir.path().to_path_buf(),
            agent_session_id: None,
            supports_load_session: false,
            applied_policies: Vec::new(),
        };
        store.save_meta(&meta)?;
        let path = dir.path().join("sessions/sess-1/meta.json");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        }
        let raw_meta = fs::read_to_string(path)?;
        assert!(
            !raw_meta.contains("policy_rules_unenforced"),
            "stored meta.json should omit false policy_rules_unenforced: {raw_meta}"
        );

        let loaded = store.load_all(|_| None)?;
        assert_eq!(loaded.len(), 1);
        assert!(!loaded[0].0.dto.policy_rules_unenforced);
        Ok(())
    }
}
