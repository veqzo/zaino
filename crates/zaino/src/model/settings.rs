//! Settings page view model and per-device Client settings (`DESIGN.md` §15.4).
//!
//! Daemon-persisted values go through `settings.get` / `settings.update`; editor and motion
//! preferences stay on this device in a small JSON file outside the Store.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use zaino_config::{FilePermissions, RetryClock, write_bytes_atomic_replacing};
use zaino_protocol::{
    DaemonStatusResult, SettingsGetResult, SettingsUpdateParams, SyncStatusResult, WorkspaceDto,
};

use crate::daemon_client::{DaemonClient, DaemonClientError};

mod editor;
pub(crate) mod relay;
pub(crate) use editor::EditorPreset;

/// Environment override for the Client settings directory (used by tests and portable builds).
pub(crate) const ENV_CLIENT_CONFIG_DIR: &str = "ZAINO_CLIENT_CONFIG_DIR";
/// File name for per-device Client settings.
pub(crate) const CLIENT_SETTINGS_FILE: &str = "client-settings.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RemoteDaemon {
    #[serde(flatten, deserialize_with = "load_transport")]
    pub(crate) transport: RemoteTransport,
    pub(crate) label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub(crate) enum RemoteTransport {
    SshBridge {
        destination: String,
    },
    Relay {
        #[serde(flatten)]
        target: relay::Target,
        #[serde(flatten)]
        editor: relay::EditorSettings,
    },
}

impl RemoteTransport {
    pub(crate) fn id(&self) -> &str {
        match self {
            Self::SshBridge { destination } => destination,
            Self::Relay { target, .. } => &target.id,
        }
    }
}

fn load_transport<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<RemoteTransport, D::Error> {
    let mut fields = serde_json::Map::deserialize(deserializer)?;
    // Before transport selection, all saved remote entries used the SSH Bridge.
    fields
        .entry("transport")
        .or_insert_with(|| "ssh_bridge".into());
    serde_json::from_value(fields.into()).map_err(serde::de::Error::custom)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum UiScale {
    #[default]
    #[serde(rename = "100")]
    Normal = 100,
    #[serde(rename = "110")]
    Medium = 110,
    #[serde(rename = "125")]
    Large = 125,
    #[serde(rename = "150")]
    Largest = 150,
}

impl UiScale {
    pub(crate) fn rem_size(self) -> gpui::Pixels {
        gpui::px(crate::theme::BASE_REM * f32::from(self as u8) / 100.)
    }
    pub(crate) const fn step(self, increase: bool) -> Self {
        match (self, increase) {
            (Self::Normal, true) | (Self::Large, false) => Self::Medium,
            (Self::Medium, true) | (Self::Largest, false) => Self::Large,
            (_, true) => Self::Largest,
            (_, false) => Self::Normal,
        }
    }
}

/// Per-device Client settings that never sync to `~/.zaino`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ClientSettings {
    pub(crate) daemons: Vec<RemoteDaemon>,
    /// External editor preset.
    pub editor_preset: EditorPreset,
    /// Local command template used when `editor_preset` is [`EditorPreset::Custom`].
    pub custom_local_template: String,
    /// Remote command template used when `editor_preset` is [`EditorPreset::Custom`].
    pub custom_remote_template: String,
    /// Reduce motion preference (`DESIGN.md` §5.1).
    pub reduce_motion: bool,
    pub(crate) ui_scale: UiScale,
    /// Harnesses whose Usage values show in the Sidebar; `None` means no saved choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) usage_pins: Option<Vec<String>>,
    /// User overrides for default shortcuts, keyed by action id.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) shortcuts: std::collections::BTreeMap<String, String>,
}

impl Default for ClientSettings {
    fn default() -> Self {
        Self {
            daemons: Vec::new(),
            editor_preset: EditorPreset::VsCode,
            custom_local_template: "code --goto {path}:{line}".to_owned(),
            custom_remote_template: String::new(),
            reduce_motion: false,
            ui_scale: UiScale::Normal,
            usage_pins: None,
            shortcuts: std::collections::BTreeMap::new(),
        }
    }
}

impl ClientSettings {
    /// Returns the local command template for the active preset.
    pub fn local_template(&self) -> &str {
        match self.editor_preset {
            EditorPreset::Custom => &self.custom_local_template,
            preset => preset.local_template().unwrap_or_default(),
        }
    }

    pub(crate) fn remote_template(&self) -> &str {
        match self.editor_preset {
            EditorPreset::VsCode if cfg!(windows) => {
                "code.cmd --remote ssh-remote+{host} --goto {path}:{line}"
            }
            EditorPreset::Cursor if cfg!(windows) => {
                "cursor.cmd --remote ssh-remote+{host} --goto {path}:{line}"
            }
            EditorPreset::VsCode => "code --remote ssh-remote+{host} --goto {path}:{line}",
            EditorPreset::Cursor => "cursor --remote ssh-remote+{host} --goto {path}:{line}",
            EditorPreset::Zed => "zed ssh://{host}{path}",
            EditorPreset::Custom => &self.custom_remote_template,
        }
    }

    /// Loads settings from `path`, returning defaults when the file does not exist.
    pub fn load_from_path(path: &Path) -> Result<Self, ClientSettingsError> {
        load_client_json(path)
    }

    /// Writes settings atomically, creating the parent directory when needed.
    pub fn save_to_path(&self, path: &Path) -> Result<(), ClientSettingsError> {
        let previous = Self::load_from_path(path).ok();
        save_client_json(self, path)?;
        if let Some(previous) = previous {
            for daemon in previous.daemons {
                if let RemoteTransport::Relay { target, .. } = daemon.transport
                    && !self.daemons.iter().any(|entry| matches!(&entry.transport,
                        RemoteTransport::Relay {target: kept,..} if kept.token_name() == target.token_name()))
                {
                    target.remove_token(path).map_err(|source| ClientSettingsError::Write {
                        path: path.to_owned(), source
                    })?;
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn load_client_json<T: Default + serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<T, ClientSettingsError> {
    match std::fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw).map_err(ClientSettingsError::Parse),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(source) => Err(ClientSettingsError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

struct ClientClock;

impl RetryClock for ClientClock {
    fn sleep(&self, duration: Duration) {
        sleep_without_blocking_async_worker(duration);
    }
}

/// Sleeps for `duration`. On the Client's multi-thread runtime, hands the worker's
/// tasks to another thread before blocking, so retries do not stall async work.
fn sleep_without_blocking_async_worker(duration: Duration) {
    use tokio::runtime::{Handle, RuntimeFlavor};

    match Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| std::thread::sleep(duration));
        }
        _ => std::thread::sleep(duration),
    }
}

pub(crate) fn save_client_json<T: Serialize>(
    value: &T,
    path: &Path,
) -> Result<(), ClientSettingsError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| ClientSettingsError::Write {
            path: path.to_path_buf(),
            source,
        })?;
    }
    let raw = serde_json::to_string_pretty(value).map_err(ClientSettingsError::Serialize)?;
    // Unix needs `0600`. On Windows the user folder already protects the file, and
    // `UserOnly` would start ACL tools for each save on the calling thread.
    let permissions = if cfg!(windows) {
        FilePermissions::Default
    } else {
        FilePermissions::UserOnly
    };
    // Serialize in-process replaces so concurrent saves do not fight for the target.
    // The OS retry still covers contention from other processes.
    let _replace_guard = CLIENT_SETTINGS_REPLACE_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    write_bytes_atomic_replacing(path, raw.as_bytes(), permissions, &ClientClock).map_err(
        |source| ClientSettingsError::Write {
            path: path.to_path_buf(),
            source,
        },
    )
}

static CLIENT_SETTINGS_REPLACE_LOCK: Mutex<()> = Mutex::new(());

/// Resolves the per-device Client settings path.
pub(crate) fn client_settings_path() -> Result<PathBuf, ClientSettingsError> {
    client_settings_path_for(std::env::var_os(ENV_CLIENT_CONFIG_DIR))
}

/// Resolves the per-device Client settings path for an explicit optional override.
pub(crate) fn client_settings_path_for(
    config_dir: Option<std::ffi::OsString>,
) -> Result<PathBuf, ClientSettingsError> {
    if let Some(dir) = config_dir {
        return Ok(PathBuf::from(dir).join(CLIENT_SETTINGS_FILE));
    }
    let dirs =
        ProjectDirs::from("", "", "zaino-client").ok_or(ClientSettingsError::MissingOsDirs)?;
    Ok(dirs.config_dir().join(CLIENT_SETTINGS_FILE))
}

/// Errors produced while reading or writing per-device Client settings.
#[derive(Debug, Error)]
pub enum ClientSettingsError {
    /// The OS config directory could not be resolved.
    #[error("could not resolve the Client config directory")]
    MissingOsDirs,
    /// Reading the settings file failed.
    #[error("failed to read Client settings `{path}`: {source}")]
    Read {
        /// Settings file path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Writing the settings file failed.
    #[error("failed to write Client settings `{path}`: {source}")]
    Write {
        /// Settings file path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The JSON payload was invalid.
    #[error("failed to parse Client settings: {0}")]
    Parse(#[source] serde_json::Error),
    /// Serializing the settings failed.
    #[error("failed to serialize Client settings: {0}")]
    Serialize(#[source] serde_json::Error),
}

/// Editable text field on the Settings page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsField {
    /// Machine name.
    Machine,
    /// Store git remote URL.
    Remote,
    /// New directory search root.
    SearchRoot,
    /// Repository path to register as a Workspace.
    WorkspacePath,
    /// Custom editor command template.
    CustomTemplate,
    RemoteTemplate,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct DaemonDraft {
    tickets: Option<bool>,
    machine: String,
    remote: String,
    search_roots: Vec<String>,
}

/// Result of requesting a per-device Client settings save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SaveStart {
    /// Start writing immediately.
    Start {
        /// Generation of this save.
        generation: u64,
        /// Resolved settings path.
        path: PathBuf,
    },
    /// Another save is in flight; the latest request replaces any older queued request.
    Queued,
}

/// Result of finishing a per-device Client settings save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SaveFinish {
    /// This completion does not belong to the active write.
    Stale,
    /// Start the queued save next.
    StartNext {
        /// Generation of the queued save.
        generation: u64,
        /// Resolved settings path.
        path: PathBuf,
        /// Whether the finished save was superseded by a newer request.
        superseded: bool,
    },
    /// No save is queued.
    Idle {
        /// Whether the finished save was superseded by a newer request.
        superseded: bool,
    },
}

/// Pure save queue for per-device Client settings.
#[derive(Debug, Default)]
pub(crate) struct ClientSaveQueue {
    sequence: u64,
    in_flight: Option<u64>,
    queued_path: Option<PathBuf>,
}

impl ClientSaveQueue {
    /// Requests a save, queueing it when another save is in flight.
    pub fn request(&mut self, path: PathBuf) -> SaveStart {
        self.sequence = self.sequence.wrapping_add(1);
        if self.in_flight.is_some() {
            self.queued_path = Some(path);
            return SaveStart::Queued;
        }
        self.in_flight = Some(self.sequence);
        SaveStart::Start {
            generation: self.sequence,
            path,
        }
    }

    /// Marks a save finished and reports whether the queued save should start.
    pub fn finish(&mut self, generation: u64) -> SaveFinish {
        if self.in_flight != Some(generation) {
            return SaveFinish::Stale;
        }
        self.in_flight = None;
        let superseded = generation != self.sequence;
        if let Some(path) = self.queued_path.take() {
            self.sequence = self.sequence.wrapping_add(1);
            self.in_flight = Some(self.sequence);
            SaveFinish::StartNext {
                generation: self.sequence,
                path,
                superseded,
            }
        } else {
            SaveFinish::Idle { superseded }
        }
    }
}

/// Live draft captured when a `settings.update` request starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SettingsDraft {
    tickets: Option<bool>,
    machine: String,
    remote: String,
    search_roots: Vec<String>,
}

/// Result of one Settings load request.
#[derive(Debug, Clone)]
pub(crate) struct SettingsSnapshot {
    daemon: DaemonStatusResult,
    settings: SettingsGetResult,
    sync: SyncStatusResult,
    workspaces: Vec<WorkspaceDto>,
}

/// Pure view model for the Settings page.
#[derive(Debug, Clone, Default)]
pub(crate) struct SettingsViewModel {
    pub(crate) show_github_tickets: Option<bool>,
    pub(crate) client: super::shared::Shared<ClientSettings>,
    daemon: Option<DaemonStatusResult>,
    sync: Option<SyncStatusResult>,
    machine: String,
    remote: String,
    search_roots: Vec<String>,
    new_root: String,
    workspace_path: String,
    workspaces: Vec<WorkspaceDto>,
    saved: DaemonDraft,
    error: Option<String>,
    notice: Option<String>,
}

impl SettingsViewModel {
    /// Creates a model from already loaded per-device settings.
    pub fn new(client: ClientSettings) -> Self {
        let mut model = Self::default();
        model.set_client_settings(client);
        model
    }

    /// Replaces the per-device Client settings.
    pub fn set_client_settings(&mut self, client: ClientSettings) {
        self.client.replace(client);
    }

    /// Returns the per-device Client settings.
    pub fn client_settings(&self) -> &ClientSettings {
        &self.client
    }

    /// Applies a `daemon.status` payload.
    pub fn apply_daemon_status(&mut self, status: DaemonStatusResult) {
        self.daemon = Some(status);
    }
    /// Applies a `settings.get` or `settings.update` payload and resets the dirty baseline.
    /// Applies a `settings.get` payload by replacing all drafts.
    #[cfg(test)]
    pub fn apply_settings(&mut self, settings: &SettingsGetResult) {
        self.apply_server_settings(settings, false);
    }

    fn apply_server_settings(&mut self, settings: &SettingsGetResult, keep_changes: bool) {
        if !keep_changes || self.show_github_tickets == self.saved.tickets {
            self.show_github_tickets = Some(settings.show_github_tickets);
        }
        let server_machine = settings.machine.clone().unwrap_or_default();
        let server_remote = settings.remote.clone().unwrap_or_default();
        let machine_changed = keep_changes && self.machine.trim() != self.saved.machine;
        let remote_changed = keep_changes && self.remote.trim() != self.saved.remote;
        let roots_changed = keep_changes && self.search_roots != self.saved.search_roots;
        if !machine_changed {
            self.machine.clone_from(&server_machine);
        }
        if !remote_changed {
            self.remote.clone_from(&server_remote);
        }
        if !roots_changed {
            self.search_roots.clone_from(&settings.search_roots);
        }
        self.saved = DaemonDraft {
            tickets: Some(settings.show_github_tickets),
            machine: server_machine,
            remote: server_remote,
            search_roots: settings.search_roots.clone(),
        };
    }

    /// Applies a `sync.status` payload used for the read-only branch and Store path rows.
    pub fn apply_sync_status(&mut self, status: SyncStatusResult) {
        self.sync = Some(status);
    }

    /// Fetches Daemon status, local settings, sync branch and Workspaces without mutating the model.
    pub async fn fetch(client: &dyn DaemonClient) -> Result<SettingsSnapshot, DaemonClientError> {
        let (daemon, settings, sync, workspaces) = tokio::try_join!(
            client.daemon_status(),
            client.settings_get(),
            client.sync_status(),
            client.workspace_list(),
        )?;
        Ok(SettingsSnapshot {
            daemon,
            settings,
            sync,
            workspaces: workspaces.workspaces,
        })
    }

    /// Applies one result from [`Self::fetch`].
    pub fn apply_snapshot(&mut self, snapshot: SettingsSnapshot) {
        self.apply_daemon_status(snapshot.daemon);
        self.apply_server_settings(&snapshot.settings, true);
        self.apply_sync_status(snapshot.sync);
        self.workspaces = snapshot.workspaces;
        self.error = None;
    }

    /// Returns the Workspaces known to the Settings page.
    pub fn workspaces(&self) -> &[WorkspaceDto] {
        &self.workspaces
    }

    /// Replaces the Workspace list from a fresh `workspace.list` response.
    pub fn set_workspaces(&mut self, workspaces: Vec<WorkspaceDto>) {
        self.workspaces = workspaces;
    }

    /// Adds or updates one Workspace after a successful mutation.
    pub fn upsert_workspace(&mut self, workspace: WorkspaceDto) {
        if let Some(existing) = self
            .workspaces
            .iter_mut()
            .find(|entry| entry.id == workspace.id)
        {
            *existing = workspace;
        } else {
            self.workspaces.push(workspace);
        }
    }

    /// Removes one Workspace after the Daemon archived it.
    pub fn remove_workspace(&mut self, id: &str) -> bool {
        let before = self.workspaces.len();
        self.workspaces.retain(|workspace| workspace.id != id);
        self.workspaces.len() != before
    }

    /// Loads Daemon status, local settings, and sync branch from the Daemon.
    #[cfg(test)]
    pub async fn load(&mut self, client: &dyn DaemonClient) -> Result<(), DaemonClientError> {
        let snapshot = Self::fetch(client).await?;
        self.apply_snapshot(snapshot);
        Ok(())
    }

    pub(crate) fn discard_daemon(&mut self) {
        self.show_github_tickets = self.saved.tickets;
        self.machine.clone_from(&self.saved.machine);
        self.remote.clone_from(&self.saved.remote);
        self.search_roots.clone_from(&self.saved.search_roots);
        self.clear_status();
    }

    /// Returns whether Daemon-persisted fields differ from the loaded values.
    pub fn daemon_fields_dirty(&self) -> bool {
        self.show_github_tickets != self.saved.tickets
            || self.machine.trim() != self.saved.machine
            || self.remote.trim() != self.saved.remote
            || self.search_roots != self.saved.search_roots
    }

    /// Builds the `settings.update` parameters for the current draft.
    pub fn daemon_update_params(&self) -> SettingsUpdateParams {
        let machine = self.machine.trim().to_owned();
        let remote = self.remote.trim().to_owned();
        SettingsUpdateParams {
            machine: (machine != self.saved.machine).then_some(machine),
            remote: if remote == self.saved.remote {
                None
            } else if remote.is_empty() {
                Some(None)
            } else {
                Some(Some(remote))
            },
            search_roots: (self.search_roots != self.saved.search_roots)
                .then(|| self.search_roots.clone()),
            show_github_tickets: self
                .show_github_tickets
                .filter(|_| self.saved.tickets != self.show_github_tickets),
            recent_directories: None,
        }
    }

    /// Captures the live draft before a `settings.update` request.
    pub fn draft(&self) -> SettingsDraft {
        SettingsDraft {
            tickets: self.show_github_tickets,
            machine: self.machine.clone(),
            remote: self.remote.clone(),
            search_roots: self.search_roots.clone(),
        }
    }

    /// Applies a `settings.update` result without discarding edits made while it was in flight.
    pub fn apply_saved(&mut self, result: &SettingsGetResult, sent: &SettingsDraft) {
        if self.show_github_tickets == sent.tickets {
            self.show_github_tickets = Some(result.show_github_tickets);
        }
        let server_machine = result.machine.clone().unwrap_or_default();
        let server_remote = result.remote.clone().unwrap_or_default();
        if self.machine == sent.machine {
            self.machine.clone_from(&server_machine);
        }
        if self.remote == sent.remote {
            self.remote.clone_from(&server_remote);
        }
        if self.search_roots == sent.search_roots {
            self.search_roots.clone_from(&result.search_roots);
        }
        self.saved = DaemonDraft {
            tickets: Some(result.show_github_tickets),
            machine: server_machine,
            remote: server_remote,
            search_roots: result.search_roots.clone(),
        };
        self.notice = Some("Settings saved".to_owned());
        self.error = None;
    }

    /// Persists the Daemon-persisted fields through `settings.update`.
    #[cfg(test)]
    pub async fn save_daemon(
        &mut self,
        client: &dyn DaemonClient,
    ) -> Result<(), DaemonClientError> {
        self.error = None;
        self.notice = None;
        let params = self.daemon_update_params();
        if params == SettingsUpdateParams::default() {
            self.notice = Some("No changes to save".to_owned());
            return Ok(());
        }
        let sent = self.draft();
        match client.settings_update(params).await {
            Ok(settings) => {
                self.apply_saved(&settings, &sent);
                Ok(())
            }
            Err(err) => {
                self.error = Some(err.to_string());
                Err(err)
            }
        }
    }

    /// Applies a `daemon.restart` result.
    pub fn apply_restart(
        &mut self,
        restart: &zaino_protocol::DaemonRestartResult,
    ) -> Result<(), DaemonClientError> {
        if restart.accepted {
            self.notice = Some(restart.message.clone());
            self.error = None;
            Ok(())
        } else {
            self.error = Some(restart.message.clone());
            Err(DaemonClientError::Rpc {
                code: zaino_protocol::INTERNAL_ERROR,
                message: restart.message.clone(),
                data: None,
            })
        }
    }

    /// Requests a graceful `daemon.restart`.
    #[cfg(test)]
    pub async fn restart_daemon(
        &mut self,
        client: &dyn DaemonClient,
    ) -> Result<String, DaemonClientError> {
        match client.daemon_restart().await {
            Ok(restart) => {
                self.apply_restart(&restart)?;
                Ok(restart.message)
            }
            Err(err) => {
                self.error = Some(err.to_string());
                Err(err)
            }
        }
    }

    /// Sets the Machine name draft.
    #[cfg(test)]
    pub fn set_machine(&mut self, machine: impl Into<String>) {
        self.machine = machine.into();
    }

    /// Sets the git remote draft.
    #[cfg(test)]
    pub fn set_remote(&mut self, remote: impl Into<String>) {
        self.remote = remote.into();
    }

    /// Sets the new directory search-root draft.
    #[cfg(test)]
    pub fn set_new_root(&mut self, root: impl Into<String>) {
        self.new_root = root.into();
    }

    /// Adds the current new-root draft. Returns `true` when a root was added.
    pub fn add_new_root(&mut self) -> bool {
        let root = self.new_root.trim().to_owned();
        self.new_root.clear();
        if root.is_empty() || self.search_roots.iter().any(|existing| existing == &root) {
            return false;
        }
        self.search_roots.push(root);
        true
    }

    /// Removes a search root by index.
    pub fn remove_search_root(&mut self, index: usize) -> bool {
        if index >= self.search_roots.len() {
            return false;
        }
        self.search_roots.remove(index);
        true
    }

    /// Sets the editor preset.
    pub fn set_editor_preset(&mut self, preset: EditorPreset) {
        self.client.editor_preset = preset;
    }

    /// Sets the Reduce motion preference.
    pub fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.client.reduce_motion = reduce_motion;
    }

    /// Replaces the draft of a text field.
    pub(crate) fn set_text(&mut self, field: SettingsField, text: String) {
        let draft = match field {
            SettingsField::Machine => &mut self.machine,
            SettingsField::Remote => &mut self.remote,
            SettingsField::SearchRoot => &mut self.new_root,
            SettingsField::WorkspacePath => &mut self.workspace_path,
            SettingsField::CustomTemplate => &mut self.client.custom_local_template,
            SettingsField::RemoteTemplate => &mut self.client.custom_remote_template,
        };
        *draft = text;
    }

    /// Returns the Machine name draft.
    pub fn machine(&self) -> &str {
        &self.machine
    }

    /// Returns the git remote draft.
    pub fn remote(&self) -> &str {
        &self.remote
    }

    /// Returns the new directory search-root draft.
    pub fn new_root(&self) -> &str {
        &self.new_root
    }

    /// Returns the new Workspace repository path draft.
    pub fn workspace_path(&self) -> &str {
        &self.workspace_path
    }

    /// Clears the Workspace repository path draft.
    pub fn clear_workspace_path(&mut self) {
        self.workspace_path.clear();
    }

    /// Clears any displayed notice message.
    pub fn clear_notice(&mut self) {
        self.notice = None;
    }

    /// Clears old notices and errors before the developer starts a new action.
    pub fn clear_status(&mut self) {
        self.notice = None;
        self.error = None;
    }

    /// Returns the directory search roots draft.
    pub fn search_roots(&self) -> &[String] {
        &self.search_roots
    }

    /// Returns the last `daemon.status` payload.
    pub const fn daemon_status(&self) -> Option<&DaemonStatusResult> {
        self.daemon.as_ref()
    }

    /// Returns the Store root reported by `daemon.status`.
    pub fn store_path(&self) -> Option<&str> {
        self.daemon
            .as_ref()
            .map(|status| status.store_root.as_str())
    }

    /// Returns the current Store branch reported by `sync.status`.
    pub fn branch(&self) -> Option<&str> {
        self.sync
            .as_ref()
            .and_then(|status| status.branch.as_deref())
    }

    /// Returns the last error message.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Records a user-facing error.
    pub fn set_error(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
        self.notice = None;
    }

    /// Returns the last notice message.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Records a user-facing notice.
    pub fn set_notice(&mut self, message: impl Into<String>) {
        self.notice = Some(message.into());
        self.error = None;
    }

    /// Returns the editor preset.
    pub fn editor_preset(&self) -> EditorPreset {
        self.client.editor_preset
    }

    /// Returns the custom local editor template.
    pub fn custom_template(&self) -> &str {
        &self.client.custom_local_template
    }

    /// Returns the Reduce motion preference.
    pub fn reduce_motion(&self) -> bool {
        self.client.reduce_motion
    }
}

#[cfg(test)]
mod tests {
    use zaino_protocol::{
        DaemonStatusResult, ProtocolVersion, SettingsGetResult, SettingsUpdateParams,
        SyncStatusResult,
    };

    use super::{
        CLIENT_SETTINGS_FILE, ClientClock, ClientSettings, EditorPreset, SettingsViewModel,
        UiScale, client_settings_path_for,
    };
    use crate::daemon_client::MockDaemonClient;
    use zaino_config::RetryClock as _;

    fn daemon_status() -> DaemonStatusResult {
        DaemonStatusResult {
            version: "1.2.3".to_owned(),
            protocol_version: ProtocolVersion::CURRENT,
            machine: Some("laptop".to_owned()),
            store_root: "/home/me/.zaino".to_owned(),
            config_dir: "/home/me/.config/zaino".to_owned(),
            data_dir: "/home/me/.local/share/zaino".to_owned(),
            remote: Some("git@example.com:zaino.git".to_owned()),
            supported_harnesses: Vec::new(),
        }
    }

    #[test]
    fn ticket_draft_tracks_each_daemon_independently() {
        let mut first = SettingsViewModel::new(ClientSettings::default());
        let mut second = SettingsViewModel::new(ClientSettings::default());
        for model in [&mut first, &mut second] {
            model.apply_settings(&settings_get());
            model.show_github_tickets = Some(false);
            assert!(model.daemon_fields_dirty());
            assert_eq!(
                model.daemon_update_params().show_github_tickets,
                Some(false)
            );
        }
        let mut saved = settings_get();
        saved.show_github_tickets = false;
        first.apply_saved(&saved, &first.draft());
        second.set_error("offline");
        assert!(!first.daemon_fields_dirty());
        assert!(second.daemon_fields_dirty());
        assert_eq!(
            second.daemon_update_params().show_github_tickets,
            Some(false)
        );
    }
    fn settings_get() -> SettingsGetResult {
        SettingsGetResult {
            machine: Some("laptop".to_owned()),
            remote: Some("git@example.com:zaino.git".to_owned()),
            search_roots: vec!["/home/me/code".to_owned()],
            show_github_tickets: true,
            recent_directories: Vec::new(),
        }
    }

    #[tokio::test]
    async fn settings_loads_daemon_status_settings_and_branch_from_mock() {
        let mock = MockDaemonClient::new();
        mock.set_daemon_status(daemon_status());
        mock.set_settings(settings_get());
        mock.set_sync_status(SyncStatusResult {
            initialized: true,
            remote: Some("git@example.com:zaino.git".to_owned()),
            branch: Some("main".to_owned()),
            dirty: false,
            ahead: 0,
            behind: 0,
            state: "idle".to_owned(),
        });

        let mut model = SettingsViewModel::new(ClientSettings::default());
        model.load(&mock).await.expect("load");

        assert_eq!(
            model.daemon_status().map(|s| s.version.as_str()),
            Some("1.2.3")
        );
        assert_eq!(model.machine(), "laptop");
        assert_eq!(model.remote(), "git@example.com:zaino.git");
        assert_eq!(model.search_roots(), ["/home/me/code"]);
        assert_eq!(model.branch(), Some("main"));
        assert_eq!(model.store_path(), Some("/home/me/.zaino"));
        assert!(!model.daemon_fields_dirty());
    }

    #[tokio::test]
    async fn settings_update_persists_machine_remote_and_roots_through_mock() {
        let mock = MockDaemonClient::new();
        mock.set_settings(settings_get());
        let mut model = SettingsViewModel::new(ClientSettings::default());
        model.load(&mock).await.expect("load");

        model.set_machine("desktop");
        model.set_remote("git@example.com:other.git");
        model.set_new_root("/home/me/work");
        assert!(model.add_new_root());
        assert!(!model.add_new_root(), "empty draft adds nothing");
        assert!(model.daemon_fields_dirty());

        model.save_daemon(&mock).await.expect("save");
        assert_eq!(mock.settings_update_count(), 1);
        let update = mock.last_settings_update().expect("update params");
        assert_eq!(update.machine.as_deref(), Some("desktop"));
        assert_eq!(
            update.remote,
            Some(Some("git@example.com:other.git".to_owned()))
        );
        assert_eq!(
            update.search_roots,
            Some(vec!["/home/me/code".to_owned(), "/home/me/work".to_owned()])
        );
        assert_eq!(model.machine(), "desktop");
        assert!(!model.daemon_fields_dirty());
        assert_eq!(model.notice(), Some("Settings saved"));
    }

    #[tokio::test]
    async fn settings_update_only_sends_changed_fields() {
        let mock = MockDaemonClient::new();
        mock.set_settings(settings_get());
        let mut model = SettingsViewModel::new(ClientSettings::default());
        model.load(&mock).await.expect("load");

        assert_eq!(
            model.daemon_update_params(),
            SettingsUpdateParams::default()
        );

        model.set_new_root("/tmp/code");
        assert!(model.add_new_root());
        let update = model.daemon_update_params();
        assert_eq!(update.machine, None);
        assert_eq!(update.remote, None);
        assert_eq!(
            update.search_roots,
            Some(vec!["/home/me/code".to_owned(), "/tmp/code".to_owned()])
        );
    }

    #[test]
    fn daemon_scope_device_settings_survive_preference_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("client-settings.json");
        std::fs::write(
            &path,
            r#"{"daemons":[{"destination":"a@host","label":"Build"}]}"#,
        )
        .unwrap();
        let mut settings = ClientSettings::load_from_path(&path).unwrap();
        settings.reduce_motion = true;
        settings.save_to_path(&path).unwrap();
        let loaded = ClientSettings::load_from_path(&path).unwrap();
        assert_eq!(
            serde_json::to_value(&loaded.daemons[0]).unwrap()["transport"],
            "ssh_bridge"
        );
        assert_eq!(loaded.daemons[0].label, "Build");
        assert_eq!(loaded.daemons[0].transport.id(), "a@host");
    }

    #[tokio::test]
    async fn restart_daemon_calls_the_mock_restart_once() {
        let mock = MockDaemonClient::new();
        let mut model = SettingsViewModel::new(ClientSettings::default());
        let message = model.restart_daemon(&mock).await.expect("restart");
        assert_eq!(mock.restart_count(), 1);
        assert_eq!(message, "mock restart accepted");
        assert_eq!(model.notice(), Some("mock restart accepted"));
    }

    #[tokio::test]
    async fn rejected_restart_is_surfaced_as_an_error() {
        let mock = MockDaemonClient::new();
        mock.set_restart_accepted(false);
        let mut model = SettingsViewModel::new(ClientSettings::default());
        let error = model.restart_daemon(&mock).await.expect_err("rejected");
        assert!(error.to_string().contains("mock restart rejected"));
        assert_eq!(model.error(), Some("mock restart rejected"));
    }

    #[test]
    fn client_settings_round_trip_editor_and_reduce_motion() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let path = tmp.path().join("client-settings.json");
        let mut settings = ClientSettings {
            editor_preset: EditorPreset::Custom,
            custom_local_template: "my-editor --line {line} {path}".to_owned(),
            reduce_motion: true,
            ..ClientSettings::default()
        };
        settings.save_to_path(&path).expect("save");

        let loaded = ClientSettings::load_from_path(&path).expect("load");
        assert_eq!(loaded, settings);

        settings.reduce_motion = false;
        settings.save_to_path(&path).expect("overwrite");
        let loaded = ClientSettings::load_from_path(&path).expect("reload");
        assert!(!loaded.reduce_motion);
        assert_eq!(
            std::fs::read_dir(tmp.path())
                .expect("read dir")
                .map(|entry| entry.expect("entry").file_name())
                .collect::<Vec<_>>(),
            vec![std::ffi::OsString::from("client-settings.json")]
        );
    }

    #[test]
    fn client_settings_with_removed_sidebar_progress_setting_load_and_save_without_it() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let path = tmp.path().join("client-settings.json");
        std::fs::write(
            &path,
            r#"{"show_session_progress_in_sidebar":false,"reduce_motion":true,"editor_preset":"zed","ui_scale":"125","custom_local_template":"my-editor {path}"}"#,
        )
        .expect("write old settings");

        let loaded = ClientSettings::load_from_path(&path).expect("load old settings");
        assert!(loaded.reduce_motion);
        assert_eq!(loaded.editor_preset, EditorPreset::Zed);
        assert_eq!(loaded.ui_scale, UiScale::Large);
        assert_eq!(loaded.custom_local_template, "my-editor {path}");

        loaded.save_to_path(&path).expect("save settings");
        let raw = std::fs::read_to_string(&path).expect("read saved settings");
        let saved: serde_json::Value = serde_json::from_str(&raw).expect("saved JSON");
        assert!(
            saved.get("show_session_progress_in_sidebar").is_none(),
            "the removed setting is not saved again: {raw}"
        );
        assert_eq!(saved["reduce_motion"], true);
        assert_eq!(saved["editor_preset"], "zed");
        assert_eq!(saved["ui_scale"], "125");
        assert_eq!(
            ClientSettings::load_from_path(&path).expect("reload settings"),
            loaded
        );
    }

    #[test]
    fn client_settings_usage_pins_keep_no_choice_apart_from_an_empty_choice() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let path = tmp.path().join("client-settings.json");
        let default = ClientSettings::default();
        assert_eq!(default.usage_pins, None);
        default.save_to_path(&path).expect("save defaults");
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert!(
            saved.get("usage_pins").is_none(),
            "no saved choice must not write a pins value: {saved}"
        );

        let mut chosen = ClientSettings {
            usage_pins: Some(Vec::new()),
            ..ClientSettings::default()
        };
        chosen.save_to_path(&path).expect("save empty choice");
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(saved["usage_pins"], serde_json::json!([]));
        let loaded = ClientSettings::load_from_path(&path).expect("reload empty choice");
        assert_eq!(loaded.usage_pins, Some(Vec::new()));

        chosen.usage_pins = Some(vec!["alpha".into(), "beta".into()]);
        chosen.save_to_path(&path).expect("save pins");
        let loaded = ClientSettings::load_from_path(&path).expect("reload pins");
        assert_eq!(loaded.usage_pins, Some(vec!["alpha".into(), "beta".into()]));

        std::fs::write(
            &path,
            r#"{"reduce_motion":true,"editor_preset":"zed","custom_local_template":"my-editor {path}"}"#,
        )
        .expect("write old settings");
        let loaded = ClientSettings::load_from_path(&path).expect("load old settings");
        assert_eq!(loaded.usage_pins, None);
        assert!(loaded.reduce_motion);
        assert_eq!(loaded.editor_preset, EditorPreset::Zed);
    }

    #[test]
    fn client_settings_unknown_usage_pin_keeps_other_settings() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let path = tmp.path().join("client-settings.json");
        std::fs::write(
            &path,
            r#"{"usage_pins":["alpha","future-harness"],"reduce_motion":true,"editor_preset":"cursor","ui_scale":"110"}"#,
        )
        .expect("write settings");
        let loaded = ClientSettings::load_from_path(&path).expect("load settings");
        assert_eq!(
            loaded.usage_pins,
            Some(vec!["alpha".into(), "future-harness".into()])
        );
        assert!(loaded.reduce_motion);
        assert_eq!(loaded.editor_preset, EditorPreset::Cursor);
        assert_eq!(loaded.ui_scale, UiScale::Medium);
    }

    #[test]
    fn missing_client_settings_file_returns_defaults() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let loaded =
            ClientSettings::load_from_path(&tmp.path().join("missing.json")).expect("defaults");
        assert_eq!(loaded, ClientSettings::default());
    }

    #[test]
    fn invalid_client_settings_file_is_reported_not_replaced_with_defaults() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let path = tmp.path().join("client-settings.json");
        std::fs::write(&path, "{not json").expect("write invalid");
        let error = ClientSettings::load_from_path(&path).expect_err("parse error");
        assert!(
            error
                .to_string()
                .contains("failed to parse Client settings")
        );
    }

    #[test]
    fn settings_path_honors_an_explicit_override() {
        let override_dir = std::ffi::OsString::from("/tmp/zaino-client-override");
        let path = client_settings_path_for(Some(override_dir)).expect("path");
        assert_eq!(
            path,
            std::path::PathBuf::from("/tmp/zaino-client-override").join(CLIENT_SETTINGS_FILE)
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_editor_presets_use_cmd_shims() {
        assert!(
            EditorPreset::VsCode
                .local_template()
                .expect("vscode")
                .starts_with("code.cmd ")
        );
        assert!(
            EditorPreset::Cursor
                .local_template()
                .expect("cursor")
                .starts_with("cursor.cmd ")
        );
    }

    #[test]
    fn dirty_check_ignores_surrounding_whitespace() {
        let mut model = SettingsViewModel::new(ClientSettings::default());
        model.apply_settings(&settings_get());
        model.set_machine(" laptop ");
        model.set_remote(" git@example.com:zaino.git ");
        assert!(!model.daemon_fields_dirty());
        assert_eq!(
            model.daemon_update_params(),
            SettingsUpdateParams::default()
        );
    }

    #[test]
    fn save_result_keeps_edits_made_while_the_request_was_in_flight() {
        let mut model = SettingsViewModel::new(ClientSettings::default());
        model.apply_settings(&settings_get());
        model.set_machine("desktop");
        let sent = model.draft();

        model.set_machine("desk");
        model.apply_saved(
            &SettingsGetResult {
                machine: Some("desktop".to_owned()),
                remote: Some("git@example.com:zaino.git".to_owned()),
                search_roots: vec!["/home/me/code".to_owned()],
                show_github_tickets: true,
                recent_directories: Vec::new(),
            },
            &sent,
        );

        assert_eq!(model.machine(), "desk");
        assert!(model.daemon_fields_dirty());
    }

    #[test]
    fn load_snapshot_keeps_client_settings_untouched() {
        let mut model = SettingsViewModel::new(ClientSettings::default());
        model.set_reduce_motion(true);
        model.set_editor_preset(EditorPreset::Zed);
        model.apply_snapshot(super::SettingsSnapshot {
            daemon: daemon_status(),
            settings: settings_get(),
            sync: SyncStatusResult {
                initialized: true,
                remote: Some("git@example.com:zaino.git".to_owned()),
                branch: Some("main".to_owned()),
                dirty: false,
                ahead: 0,
                behind: 0,
                state: "idle".to_owned(),
            },
            workspaces: Vec::new(),
        });

        assert!(model.reduce_motion());
        assert_eq!(model.editor_preset(), EditorPreset::Zed);
        assert_eq!(model.machine(), "laptop");
    }

    #[test]
    fn load_snapshot_keeps_user_changed_fields_and_updates_their_saved_value() {
        let mut model = SettingsViewModel::new(ClientSettings::default());
        model.apply_settings(&settings_get());
        model.set_machine("desktop");

        model.apply_snapshot(super::SettingsSnapshot {
            daemon: daemon_status(),
            settings: settings_get(),
            sync: SyncStatusResult {
                initialized: true,
                remote: Some("git@example.com:zaino.git".to_owned()),
                branch: Some("main".to_owned()),
                dirty: false,
                ahead: 0,
                behind: 0,
                state: "idle".to_owned(),
            },
            workspaces: Vec::new(),
        });

        assert_eq!(model.machine(), "desktop");
        assert!(model.daemon_fields_dirty());
    }

    #[test]
    fn client_save_queue_serializes_in_flight_and_queued_saves() {
        let mut queue = super::ClientSaveQueue::default();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let path = tmp.path().join(CLIENT_SETTINGS_FILE);
        let mut model = SettingsViewModel::new(ClientSettings::default());
        model.set_editor_preset(EditorPreset::Custom);
        model.set_text(super::SettingsField::CustomTemplate, "first".to_owned());
        let first = model.client_settings().clone();

        assert_eq!(
            queue.request(path.clone()),
            super::SaveStart::Start {
                generation: 1,
                path: path.clone()
            }
        );
        model.set_text(
            super::SettingsField::CustomTemplate,
            "first-queued".to_owned(),
        );
        assert_eq!(queue.request(path.clone()), super::SaveStart::Queued);
        first.save_to_path(&path).expect("first write");

        assert_eq!(
            queue.finish(1),
            super::SaveFinish::StartNext {
                generation: 3,
                path: path.clone(),
                superseded: true
            }
        );
        let second = model.client_settings().clone();
        model.set_text(
            super::SettingsField::CustomTemplate,
            "first-queued-final".to_owned(),
        );

        assert_eq!(queue.finish(1), super::SaveFinish::Stale);
        assert_eq!(
            queue.request(path.clone()),
            super::SaveStart::Queued,
            "stale completion released the active writer"
        );
        second.save_to_path(&path).expect("second write");
        assert_eq!(
            queue.finish(3),
            super::SaveFinish::StartNext {
                generation: 5,
                path: path.clone(),
                superseded: true
            }
        );
        model.set_text(
            super::SettingsField::CustomTemplate,
            "first-queued-final-final".to_owned(),
        );
        assert_eq!(
            queue.finish(5),
            super::SaveFinish::Idle { superseded: false }
        );
    }

    #[test]
    fn saved_settings_are_private_and_replace_a_symlink_at_the_target() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let path = tmp.path().join(CLIENT_SETTINGS_FILE);
        let settings = ClientSettings::default();
        settings.save_to_path(&path).expect("save settings");
        assert_eq!(
            ClientSettings::load_from_path(&path).expect("load settings"),
            settings
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let mode = std::fs::metadata(&path)
                .expect("settings metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "settings mode was {mode:o}");

            let victim = tmp.path().join("victim.json");
            std::fs::write(&victim, "do not touch").expect("write victim");
            std::fs::remove_file(&path).expect("remove settings file");
            std::os::unix::fs::symlink(&victim, &path).expect("symlink target path");

            let updated = ClientSettings {
                reduce_motion: true,
                ..ClientSettings::default()
            };
            updated
                .save_to_path(&path)
                .expect("save over target symlink");
            assert!(
                !std::fs::symlink_metadata(&path)
                    .expect("settings metadata")
                    .file_type()
                    .is_symlink(),
                "the target must become a regular file"
            );
            assert_eq!(
                std::fs::read_to_string(&victim).expect("read victim"),
                "do not touch"
            );
            assert_eq!(
                ClientSettings::load_from_path(&path).expect("load updated settings"),
                updated
            );
        }
    }

    #[test]
    fn stale_settings_temp_file_is_preserved_and_does_not_block_saving() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let path = tmp.path().join(CLIENT_SETTINGS_FILE);
        let stale = path.with_extension("json.tmp");
        std::fs::write(&stale, "stale").expect("write stale temp");
        let foreign = tmp.path().join("foreign.txt");
        std::fs::write(&foreign, "foreign").expect("write foreign file");
        let settings = ClientSettings::default();
        settings.save_to_path(&path).expect("save settings");

        assert_eq!(
            std::fs::read_to_string(&stale).expect("read stale temp"),
            "stale"
        );
        assert_eq!(
            std::fs::read_to_string(&foreign).expect("read foreign file"),
            "foreign"
        );
        assert_eq!(
            ClientSettings::load_from_path(&path).expect("load settings"),
            settings
        );
        let mut entries = std::fs::read_dir(tmp.path())
            .expect("read dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect::<Vec<_>>();
        entries.sort();
        assert_eq!(
            entries,
            vec![
                std::ffi::OsString::from("client-settings.json"),
                std::ffi::OsString::from("client-settings.json.tmp"),
                std::ffi::OsString::from("foreign.txt"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn save_preserves_a_symlink_at_a_legacy_temp_path() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let path = tmp.path().join(CLIENT_SETTINGS_FILE);
        let legacy_temp = path.with_extension("json.tmp");
        let victim = tmp.path().join("victim.json");
        std::fs::write(&victim, "do not touch").expect("write victim");
        std::os::unix::fs::symlink(&victim, &legacy_temp).expect("symlink legacy temp path");

        let settings = ClientSettings::default();
        settings.save_to_path(&path).expect("save settings");

        assert!(
            std::fs::symlink_metadata(&legacy_temp)
                .expect("legacy temp metadata")
                .file_type()
                .is_symlink(),
            "the legacy temp path is not this write's temporary file"
        );
        assert_eq!(
            std::fs::read_to_string(&victim).expect("read victim"),
            "do not touch"
        );
        assert_eq!(
            ClientSettings::load_from_path(&path).expect("load settings"),
            settings
        );
    }

    #[test]
    fn failed_save_removes_its_own_temp_file_and_no_other_file() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let path = tmp.path().join(CLIENT_SETTINGS_FILE);
        std::fs::create_dir(&path).expect("target directory");
        let foreign = tmp.path().join("foreign.txt");
        std::fs::write(&foreign, "foreign").expect("write foreign file");

        let error = ClientSettings::default()
            .save_to_path(&path)
            .expect_err("target directory refuses file replacement");
        assert!(matches!(error, super::ClientSettingsError::Write { .. }));
        assert!(path.is_dir(), "the target directory is unchanged");
        assert_eq!(
            std::fs::read_to_string(&foreign).expect("read foreign file"),
            "foreign"
        );
        let mut entries = std::fs::read_dir(tmp.path())
            .expect("read dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect::<Vec<_>>();
        entries.sort();
        assert_eq!(
            entries,
            vec![
                std::ffi::OsString::from("client-settings.json"),
                std::ffi::OsString::from("foreign.txt"),
            ]
        );
    }

    #[test]
    fn settings_replace_wait_does_not_block_async_worker() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("build runtime");
        let finished = Arc::new(AtomicBool::new(false));
        let finished_in_task = Arc::clone(&finished);
        let overlapped = runtime.block_on(async move {
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let task = tokio::spawn(async move {
                if started_tx.send(()).is_err() {
                    return;
                }
                ClientClock.sleep(std::time::Duration::from_millis(300));
                finished_in_task.store(true, Ordering::Release);
            });
            started_rx.await.expect("waiter signals start");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let overlapped = !finished.load(Ordering::Acquire);
            task.await.expect("wait task finishes");
            overlapped
        });
        assert!(overlapped, "the retry wait must let other async tasks run");
    }

    #[test]
    fn concurrent_saves_leave_one_valid_file_and_no_temporary_files() {
        use std::sync::{Arc, Barrier};

        const WORKERS: usize = 8;
        const SAVES: usize = 50;
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let path = tmp.path().join(CLIENT_SETTINGS_FILE);
        ClientSettings::default()
            .save_to_path(&path)
            .expect("initial save");

        let barrier = Arc::new(Barrier::new(WORKERS));
        std::thread::scope(|scope| {
            for worker in 0..WORKERS {
                let path = path.clone();
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    for iteration in 0..SAVES {
                        let settings = ClientSettings {
                            custom_local_template: format!("writer-{worker}-{iteration}"),
                            reduce_motion: (worker + iteration) % 2 == 0,
                            ..ClientSettings::default()
                        };
                        settings.save_to_path(&path).expect("concurrent save");
                        let raw = std::fs::read_to_string(&path).expect("read settings file");
                        let parsed: ClientSettings =
                            serde_json::from_str(&raw).expect("settings file is valid JSON");
                        assert!(parsed.custom_local_template.starts_with("writer-"));
                    }
                });
            }
        });

        let final_settings = ClientSettings::load_from_path(&path).expect("load final settings");
        assert!(final_settings.custom_local_template.starts_with("writer-"));
        let mut entries = std::fs::read_dir(tmp.path())
            .expect("read dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect::<Vec<_>>();
        entries.sort();
        assert_eq!(
            entries,
            vec![std::ffi::OsString::from("client-settings.json")],
            "no temporary file is left"
        );
    }
}

#[test]
fn device_scale_round_trip() {
    for (json, expected) in [("{}", "100"), (r#"{"ui_scale":"125"}"#, "125")] {
        let settings: ClientSettings = serde_json::from_str(json).expect("settings");
        assert_eq!(
            serde_json::to_value(settings).expect("serialize")["ui_scale"],
            expected
        );
    }
}
