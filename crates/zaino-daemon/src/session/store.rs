//! On-disk Session metadata (`meta.json`) and append-only event log (`events.jsonl`).

use std::fs::{self, OpenOptions};
use std::io::{BufRead as _, BufReader, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use crate::generate::atomic_write::write_bytes_atomic_nofollow;
use serde::{Deserialize, Serialize};
use zaino_harness::FilePermissions;
use zaino_protocol::{SessionDto, SessionEventEnvelope};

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

    /// Opens `events.jsonl` for appends and repairs a torn last line.
    pub(crate) fn open_log(&self, session_id: &str) -> std::io::Result<EventLog> {
        let dir = self.session_dir(session_id);
        fs::create_dir_all(&dir)?;
        let path = dir.join("events.jsonl");
        let mut options = OpenOptions::new();
        options.create(true).read(true).append(true);
        // The log holds Harness stderr, so only the user can read it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        // An older Daemon created logs with the default mode.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if file.metadata()?.permissions().mode() & 0o777 != 0o600 {
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
        }
        end_last_line(&mut file, &path)?;
        let len = file.seek(SeekFrom::End(0))?;
        Ok(EventLog {
            file,
            path,
            len,
            unsynced: false,
        })
    }

    /// Loads the metadata of all persisted Sessions. It does not read event logs.
    pub(crate) fn load_all(&self) -> std::io::Result<Vec<PersistedSessionMeta>> {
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

            // The event log supplies the Step when it is read.
            if let Some(progress) = &mut meta.dto.progress {
                progress.step = None;
            }
            // The current selection is historical until a live Harness advertises choices.
            for selection in [&mut meta.dto.model, &mut meta.dto.mode]
                .into_iter()
                .flatten()
            {
                selection.available.clear();
            }

            loaded.push(meta);
        }

        Ok(loaded)
    }

    /// Reads the event log of one Session, dropping a torn last line if present.
    /// A line is torn if it has no newline. Another bad line is `InvalidData`.
    /// The file is never changed. A missing log has no events.
    pub(crate) fn read_events(
        &self,
        session_id: &str,
    ) -> std::io::Result<Vec<SessionEventEnvelope>> {
        let path = self.session_dir(session_id).join("events.jsonl");
        match load_events_jsonl(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            result => result,
        }
    }
}

/// The open event log of one Session.
#[derive(Debug)]
pub(crate) struct EventLog {
    file: fs::File,
    path: PathBuf,
    /// Length after the last complete append.
    len: u64,
    unsynced: bool,
}

impl EventLog {
    /// Appends complete lines with one write. A failed write leaves no part of them.
    pub(crate) fn append(&mut self, lines: &[u8]) -> std::io::Result<()> {
        if let Err(err) = self.file.write_all(lines) {
            // The next open repairs the log if the cut fails too.
            drop(truncate(&self.path, self.len));
            return Err(err);
        }
        self.len += lines.len() as u64;
        self.unsynced = true;
        Ok(())
    }

    /// Puts all appended lines on the disk.
    pub(crate) fn sync(&mut self) -> std::io::Result<()> {
        if self.unsynced {
            #[cfg(test)]
            SYNCS.with(|syncs| syncs.set(syncs.get() + 1));
            self.file.sync_data()?;
            self.unsynced = false;
        }
        Ok(())
    }
}

#[cfg(test)]
thread_local! {
    /// Log syncs of this test thread.
    pub(super) static SYNCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// Windows does not allow a cut through a handle that only appends.
fn truncate(path: &Path, len: u64) -> std::io::Result<()> {
    OpenOptions::new().write(true).open(path)?.set_len(len)
}

/// A crash can leave a part of a line at the end. An append must not continue it.
/// The reader ignores that part, so it is cut off. A complete event gets its newline.
fn end_last_line(file: &mut fs::File, path: &Path) -> std::io::Result<()> {
    if file.seek(SeekFrom::End(0))? == 0 {
        return Ok(());
    }
    let mut last = [0];
    file.seek(SeekFrom::End(-1))?;
    file.read_exact(&mut last)?;
    if last == *b"\n" {
        return Ok(());
    }
    let mut raw = Vec::new();
    file.seek(SeekFrom::Start(0))?;
    file.read_to_end(&mut raw)?;
    let start = raw
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |at| at + 1);
    let tail = &raw[start..];
    if serde_json::from_slice::<SessionEventEnvelope>(tail).is_ok() {
        file.write_all(b"\n")
    } else {
        truncate(path, start as u64)
    }
}

fn load_events_jsonl(path: &Path) -> std::io::Result<Vec<SessionEventEnvelope>> {
    // One line at a time: the raw text of a long log does not stay in memory.
    // Bytes, not text: a torn last line can end inside a character.
    let mut reader = BufReader::new(fs::File::open(path)?);
    let mut line = Vec::new();
    let mut events = Vec::new();
    let mut number = 0_usize;

    while reader.read_until(b'\n', &mut line)? != 0 {
        if !line.trim_ascii().is_empty() {
            number += 1;
            match serde_json::from_slice::<SessionEventEnvelope>(&line) {
                Ok(event) => events.push(event),
                // Only a line without its newline is torn.
                Err(err) if !line.ends_with(b"\n") => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %err,
                        "dropping torn last line in session event log"
                    );
                }
                Err(err) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("corrupt event log line {number}: {err}"),
                    ));
                }
            }
        }
        line.clear();
    }

    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaino_protocol::SessionStateKind;

    #[cfg(unix)]
    #[test]
    fn event_log_is_user_only() -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;
        use zaino_protocol::SessionEventKind;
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
        let line = format!("{}\n", serde_json::to_string(&envelope)?);
        store.open_log("sess-1")?.append(line.as_bytes())?;
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        let before = fs::read_to_string(&path)?;
        store.open_log("sess-1")?.append(line.as_bytes())?;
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

        let loaded = store.load_all()?;
        assert_eq!(loaded.len(), 1);
        assert!(!loaded[0].dto.policy_rules_unenforced);
        Ok(())
    }
}
