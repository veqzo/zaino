//! On-disk Session metadata (`meta.json`) and append-only event log (`events.jsonl`).

use std::fs::{self, OpenOptions};
use std::io::{BufRead as _, BufReader, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use crate::generate::atomic_write::write_bytes_atomic_nofollow;
use serde::{Deserialize, Serialize};
use zaino_harness::FilePermissions;
use zaino_protocol::{SessionDto, SessionEventEnvelope, SessionStateKind};

/// Persisted metadata for a single Session stored under `<data_dir>/sessions/<id>/meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PersistedSessionMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) effective_config: Option<zaino_protocol::SessionEffectiveConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) observed: Option<zaino_protocol::TicketBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) restore_mode: Option<String>,
    pub(crate) dto: SessionDto,
    #[serde(default, skip_serializing_if = "zaino_harness::LoginMode::is_private")]
    pub(crate) login_mode: zaino_harness::LoginMode,
    #[serde(default)]
    pub(crate) orchestration: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::VecDeque::is_empty")]
    pub(crate) pending_results: std::collections::VecDeque<super::PendingResult>,
    pub(crate) cwd: PathBuf,
    pub(crate) agent_session_id: Option<String>,
    pub(crate) supports_load_session: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) applied_policies: Vec<String>,
}

/// A Session whose `meta.json` could not be read or parsed. The file is left as it is.
#[derive(Debug)]
pub(crate) struct DamagedSession {
    /// Session ID from the directory name under `<data_dir>/sessions`.
    pub(crate) id: String,
    /// Path of the damaged `meta.json`.
    pub(crate) path: PathBuf,
    /// Read or parse error.
    pub(crate) error: std::io::Error,
}

impl DamagedSession {
    /// Caller-visible error text. It names the file and says that it was not changed.
    pub(crate) fn detail(&self) -> String {
        format!(
            "The metadata of this Session is damaged: {}: {}. The file meta.json was not changed.",
            self.path.display(),
            self.error
        )
    }

    /// Placeholder metadata so the Session stays in lists and keeps its ID reserved.
    pub(crate) fn synthetic_meta(&self) -> PersistedSessionMeta {
        let detail = self.detail();
        PersistedSessionMeta {
            effective_config: None,
            observed: None,
            dto: SessionDto {
                branch: None,
                project: None,
                supports_steer: false,
                progress: None,
                id: self.id.clone(),
                workspace_id: String::new(),
                harness: String::new(),
                lineup_id: None,
                role: None,
                title: None,
                model: None,
                mode: None,
                state: SessionStateKind::Error,
                error: Some(detail),
                read_only: false,
                read_only_reason: None,
                archived: false,
                policy_rules_unenforced: false,
                latest_seq: 0,
                created_at_ms: 0,
                updated_at_ms: 0,
            },
            login_mode: zaino_harness::LoginMode::Private,
            orchestration: false,
            parent_id: None,
            restore_mode: None,
            pending_results: std::collections::VecDeque::new(),
            cwd: self.path.parent().map_or_default(Path::to_path_buf),
            agent_session_id: None,
            supports_load_session: false,
            applied_policies: Vec::new(),
        }
    }
}

/// Fixed number of threads that read Session metadata files at the same time.
const META_READ_WORKERS: usize = 8;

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

    pub(crate) fn session_dir(&self, session_id: &str) -> PathBuf {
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
    /// A damaged entry is returned as an error and does not stop the other entries.
    pub(crate) fn load_all(
        &self,
    ) -> std::io::Result<Vec<Result<PersistedSessionMeta, DamagedSession>>> {
        #[cfg(any(test, feature = "test-support"))]
        wait_for_test_load_gate(&self.sessions_root)?;
        self.load_all_with(read_meta)
    }

    fn load_all_with<F>(
        &self,
        read: F,
    ) -> std::io::Result<Vec<Result<PersistedSessionMeta, DamagedSession>>>
    where
        F: Fn(&Path) -> std::io::Result<Option<PersistedSessionMeta>> + Sync,
    {
        let entries = match fs::read_dir(&self.sessions_root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let mut paths = Vec::new();
        for entry in entries {
            let entry = entry?;
            paths.push(entry.path().join("meta.json"));
        }
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let results = read_meta_parallel(&paths, &read);
        let mut loaded = Vec::with_capacity(results.len());
        for (path, result) in paths.into_iter().zip(results) {
            match result {
                Ok(Some(meta)) => loaded.push(Ok(meta)),
                Ok(None) => {}
                Err(error) => {
                    let id = path
                        .parent()
                        .and_then(Path::file_name)
                        .map_or_default(|name| name.to_string_lossy().into_owned());
                    loaded.push(Err(DamagedSession { id, path, error }));
                }
            }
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

fn read_meta_parallel<F>(
    paths: &[PathBuf],
    read: &F,
) -> Vec<std::io::Result<Option<PersistedSessionMeta>>>
where
    F: Fn(&Path) -> std::io::Result<Option<PersistedSessionMeta>> + Sync,
{
    if paths.len() == 1 {
        return vec![read(&paths[0])];
    }
    let workers = paths.len().min(META_READ_WORKERS);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let slots: Vec<std::sync::OnceLock<std::io::Result<Option<PersistedSessionMeta>>>> = (0..paths
        .len())
        .map(|_| std::sync::OnceLock::new())
        .collect();
    let read_next = || loop {
        let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if index >= paths.len() {
            break;
        }
        let _set = slots[index].set(read(&paths[index]));
    };
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(read_next);
        }
    });
    slots
        .into_iter()
        .map(|slot| {
            slot.into_inner()
                .unwrap_or_else(|| Err(std::io::Error::other("Session metadata read did not run")))
        })
        .collect()
}

fn read_meta(path: &Path) -> std::io::Result<Option<PersistedSessionMeta>> {
    let meta_raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if skips_missing_meta(&err) => return Ok(None),
        Err(err) => return Err(err),
    };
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
        if selection.current_name.is_none() {
            selection.current_name = selection
                .available
                .iter()
                .find(|option| option.id == selection.current_id)
                .map(|option| option.name.clone());
        }
        selection.available.clear();
    }
    Ok(Some(meta))
}

fn skips_missing_meta(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

/// Pauses the session metadata load for a test until the test writes the release file.
/// A test marks its data directory with `session-load-gate`; other directories do not wait.
#[cfg(any(test, feature = "test-support"))]
fn wait_for_test_load_gate(sessions_root: &Path) -> std::io::Result<()> {
    use std::time::Duration;
    use tokio::time::Instant;

    let Some(data_dir) = sessions_root.parent() else {
        return Ok(());
    };
    let gate = data_dir.join("session-load-gate");
    match fs::symlink_metadata(&gate) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    }
    fs::write(data_dir.join("session-load-entered"), b"")?;
    let release = data_dir.join("session-load-release");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match fs::symlink_metadata(&release) {
            Ok(_) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        if Instant::now() >= deadline {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(5));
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
        let path = dir
            .path()
            .join("sessions")
            .join("sess-1")
            .join("events.jsonl");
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
            branch: None,
            project: None,
            supports_steer: false,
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
            login_mode: zaino_harness::LoginMode::Private,
            orchestration: false,
            parent_id: None,
            restore_mode: None,
            pending_results: std::collections::VecDeque::new(),
            cwd: dir.path().to_path_buf(),
            agent_session_id: None,
            supports_load_session: false,
            applied_policies: Vec::new(),
        };
        store.save_meta(&meta)?;
        let path = dir.path().join("sessions").join("sess-1").join("meta.json");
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
        let Some(Ok(meta)) = loaded.into_iter().next() else {
            return Err(std::io::Error::other("expected one valid Session"));
        };
        assert!(!raw_meta.contains("login_mode"));
        assert_eq!(meta.login_mode, zaino_harness::LoginMode::Private);
        assert!(!meta.dto.policy_rules_unenforced);
        Ok(())
    }

    fn write_meta(dir: &Path, id: &str) -> std::io::Result<()> {
        let session_dir = dir.join("sessions").join(id);
        fs::create_dir_all(&session_dir)?;
        let meta = serde_json::json!({
            "cwd": dir,
            "agent_session_id": null,
            "supports_load_session": false,
            "dto": {
                "id": id,
                "workspace_id": "ws-1",
                "harness": "fake",
                "state": "idle",
                "latest_seq": 0,
                "created_at_ms": 1,
                "updated_at_ms": 1,
                "archived": true,
            },
        });
        fs::write(session_dir.join("meta.json"), serde_json::to_vec(&meta)?)
    }

    #[test]
    fn load_reads_several_meta_files_at_the_same_time_within_the_limit() -> std::io::Result<()> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let dir = tempfile::tempdir()?;
        let store = SessionDiskStore::new(dir.path());
        for index in 0..24 {
            write_meta(dir.path(), &format!("sess-{index}"))?;
        }
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let calls = AtomicUsize::new(0);
        let loaded = store.load_all_with(|path| {
            calls.fetch_add(1, Ordering::Relaxed);
            let now = active.fetch_add(1, Ordering::Relaxed) + 1;
            peak.fetch_max(now, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(10));
            active.fetch_sub(1, Ordering::Relaxed);
            read_meta(path)
        })?;
        assert_eq!(loaded.len(), 24);
        assert!(loaded.iter().all(Result::is_ok));
        assert_eq!(calls.load(Ordering::Relaxed), 24);
        assert!(
            peak.load(Ordering::Relaxed) > 1,
            "metadata reads ran one after another"
        );
        assert!(
            peak.load(Ordering::Relaxed) <= META_READ_WORKERS,
            "more than {META_READ_WORKERS} metadata reads ran at once"
        );
        Ok(())
    }

    #[test]
    fn load_skips_entries_without_a_meta_file() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = SessionDiskStore::new(dir.path());
        write_meta(dir.path(), "sess-1")?;
        fs::write(
            dir.path().join("sessions").join("plain-file"),
            b"not a Session",
        )?;
        fs::create_dir(dir.path().join("sessions").join("empty-dir"))?;
        let loaded = store.load_all()?;
        assert_eq!(loaded.len(), 1);
        let Some(Ok(meta)) = loaded.into_iter().next() else {
            return Err(std::io::Error::other("expected one valid Session"));
        };
        assert_eq!(meta.dto.id, "sess-1");
        Ok(())
    }

    #[test]
    fn load_reports_damaged_meta_with_its_path() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = SessionDiskStore::new(dir.path());
        let session_dir = dir.path().join("sessions").join("sess-1");
        fs::create_dir_all(&session_dir)?;
        let path = session_dir.join("meta.json");
        fs::write(&path, b"{not json")?;
        let loaded = store.load_all()?;
        assert_eq!(loaded.len(), 1);
        let Some(Err(damaged)) = loaded.into_iter().next() else {
            return Err(std::io::Error::other("expected one damaged Session"));
        };
        assert_eq!(damaged.id, "sess-1");
        assert_eq!(damaged.path, path);
        assert_eq!(damaged.error.kind(), std::io::ErrorKind::InvalidData);
        assert!(damaged.detail().contains(&path.display().to_string()));
        Ok(())
    }

    #[test]
    fn load_reports_read_error_as_damaged_session() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = SessionDiskStore::new(dir.path());
        write_meta(dir.path(), "sess-1")?;
        write_meta(dir.path(), "sess-2")?;
        let loaded = store.load_all_with(|path| {
            let id = path
                .parent()
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().into_owned());
            if id.as_deref() == Some("sess-2") {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "permission denied",
                ));
            }
            read_meta(path)
        })?;
        assert_eq!(loaded.len(), 2);
        let mut valid = 0;
        let mut damaged = 0;
        for result in loaded {
            match result {
                Ok(meta) => {
                    valid += 1;
                    assert_eq!(meta.dto.id, "sess-1");
                }
                Err(damaged_session) => {
                    damaged += 1;
                    assert_eq!(damaged_session.id, "sess-2");
                    assert_eq!(
                        damaged_session.error.kind(),
                        std::io::ErrorKind::PermissionDenied
                    );
                }
            }
        }
        assert_eq!((valid, damaged), (1, 1));
        Ok(())
    }

    #[test]
    fn load_old_meta_without_current_name_recovers_name_from_list() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let session_dir = dir.path().join("sessions/sess-old");
        fs::create_dir_all(&session_dir)?;
        let path = session_dir.join("meta.json");
        let raw = serde_json::json!({
            "dto": {
                "id": "sess-old",
                "workspace_id": "ws-1",
                "harness": "fake",
                "model": {
                    "current_id": "haiku",
                    "available": [
                        {"id": "haiku", "name": "Haiku 5.5"},
                        {"id": "sonnet", "name": "Sonnet 4.5"}
                    ]
                },
                "mode": {
                    "current_id": "default",
                    "available": []
                },
                "state": "idle",
                "latest_seq": 1,
                "created_at_ms": 0,
                "updated_at_ms": 0
            },
            "cwd": dir.path(),
            "agent_session_id": null,
            "supports_load_session": false
        });
        fs::write(&path, serde_json::to_vec(&raw)?)?;

        let meta = read_meta(&path)?.expect("meta loads");
        let model = meta.dto.model.expect("model present");
        assert_eq!(model.current_id, "haiku");
        assert_eq!(model.current_name.as_deref(), Some("Haiku 5.5"));
        assert_eq!(model.available, []);

        let mode = meta.dto.mode.expect("mode present");
        assert_eq!(mode.current_id, "default");
        assert_eq!(mode.current_name, None);
        assert_eq!(mode.available, []);
        Ok(())
    }
}
