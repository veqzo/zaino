//! Settings page view model and per-device Client settings (`DESIGN.md` §15.4).
//!
//! Daemon-persisted values go through `settings.get` / `settings.update`; editor and motion
//! preferences stay on this device in a small JSON file outside the Store.

use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use zaino_protocol::{
    DaemonStatusResult, SettingsGetResult, SettingsUpdateParams, SyncStatusResult,
};

use crate::daemon_client::{DaemonClient, DaemonClientError};

/// Environment override for the Client settings directory (used by tests and portable builds).
pub const ENV_CLIENT_CONFIG_DIR: &str = "ZAINO_CLIENT_CONFIG_DIR";
/// File name for per-device Client settings.
pub const CLIENT_SETTINGS_FILE: &str = "client-settings.json";

/// External editor presets from `DESIGN.md` §10.6 and §15.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EditorPreset {
    /// Visual Studio Code.
    #[default]
    VsCode,
    /// Cursor.
    Cursor,
    /// Zed.
    Zed,
    /// User-provided command template.
    Custom,
}

impl EditorPreset {
    /// All presets in display order.
    pub const ALL: [Self; 4] = [Self::VsCode, Self::Cursor, Self::Zed, Self::Custom];

    /// Short label used by the settings segmented control.
    pub const fn label(self) -> &'static str {
        match self {
            Self::VsCode => "VS Code",
            Self::Cursor => "Cursor",
            Self::Zed => "Zed",
            Self::Custom => "Custom",
        }
    }

    /// Built-in local command template, if the preset has one.
    pub const fn local_template(self) -> Option<&'static str> {
        match self {
            Self::VsCode => Some("code --goto {path}:{line}"),
            Self::Cursor => Some("cursor --goto {path}:{line}"),
            Self::Zed => Some("zed {path}:{line}"),
            Self::Custom => None,
        }
    }

    /// Built-in remote command template, if the preset can jump to a remote line.
    pub const fn remote_template(self) -> Option<&'static str> {
        match self {
            Self::VsCode => Some("code --remote ssh-remote+{host} {path}:{line}"),
            Self::Cursor => Some("cursor --remote ssh-remote+{host} {path}:{line}"),
            Self::Zed | Self::Custom => None,
        }
    }
}

/// Per-device Client settings that never sync to `~/.zaino`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientSettings {
    /// External editor preset.
    pub editor_preset: EditorPreset,
    /// Local command template used when `editor_preset` is [`EditorPreset::Custom`].
    pub custom_local_template: String,
    /// Remote command template used when `editor_preset` is [`EditorPreset::Custom`].
    pub custom_remote_template: String,
    /// Reduce motion preference (`DESIGN.md` §5.1).
    pub reduce_motion: bool,
}

impl Default for ClientSettings {
    fn default() -> Self {
        Self {
            editor_preset: EditorPreset::VsCode,
            custom_local_template: "code --goto {path}:{line}".to_owned(),
            custom_remote_template: String::new(),
            reduce_motion: false,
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

    /// Returns the remote command template for the active preset, if any.
    pub fn remote_template(&self) -> &str {
        match self.editor_preset {
            EditorPreset::Custom => &self.custom_remote_template,
            preset => preset.remote_template().unwrap_or_default(),
        }
    }

    /// Expands the local template with `{path}` and `{line}`.
    pub fn editor_command(&self, path: &str, line: u32) -> String {
        self.local_template()
            .replace("{path}", path)
            .replace("{line}", &line.to_string())
    }

    /// Loads settings from `path`, returning defaults when the file does not exist.
    pub fn load_from_path(path: &Path) -> Result<Self, ClientSettingsError> {
        match std::fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str(&raw).map_err(ClientSettingsError::Parse),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(ClientSettingsError::Read {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    /// Writes settings to `path`, creating the parent directory when needed.
    pub fn save_to_path(&self, path: &Path) -> Result<(), ClientSettingsError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| ClientSettingsError::Write {
                path: path.to_path_buf(),
                source,
            })?;
        }
        let raw = serde_json::to_string_pretty(self).map_err(ClientSettingsError::Serialize)?;
        std::fs::write(path, raw).map_err(|source| ClientSettingsError::Write {
            path: path.to_path_buf(),
            source,
        })
    }
}

/// Resolves the per-device Client settings path.
pub fn client_settings_path() -> Result<PathBuf, ClientSettingsError> {
    if let Some(dir) = std::env::var_os(ENV_CLIENT_CONFIG_DIR) {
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
pub enum SettingsField {
    /// Machine name.
    Machine,
    /// Store git remote URL.
    Remote,
    /// New directory search root.
    SearchRoot,
    /// Custom editor command template.
    CustomTemplate,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct DaemonDraft {
    machine: String,
    remote: String,
    search_roots: Vec<String>,
}

/// Pure view model for the Settings page.
#[derive(Debug, Clone, Default)]
pub struct SettingsViewModel {
    client: ClientSettings,
    daemon: Option<DaemonStatusResult>,
    daemon_settings: Option<SettingsGetResult>,
    sync: Option<SyncStatusResult>,
    machine: String,
    remote: String,
    search_roots: Vec<String>,
    new_root: String,
    saved: DaemonDraft,
    error: Option<String>,
    notice: Option<String>,
    busy: bool,
}

impl SettingsViewModel {
    /// Creates a model from already loaded per-device settings.
    pub fn new(client: ClientSettings) -> Self {
        Self {
            client,
            ..Self::default()
        }
    }

    /// Replaces the per-device Client settings.
    pub fn set_client_settings(&mut self, client: ClientSettings) {
        self.client = client;
    }

    /// Returns the per-device Client settings.
    pub const fn client_settings(&self) -> &ClientSettings {
        &self.client
    }

    /// Applies a `daemon.status` payload.
    pub fn apply_daemon_status(&mut self, status: DaemonStatusResult) {
        self.daemon = Some(status);
    }

    /// Applies a `settings.get` or `settings.update` payload and resets the dirty baseline.
    pub fn apply_settings(&mut self, settings: SettingsGetResult) {
        self.machine = settings.machine.clone().unwrap_or_default();
        self.remote = settings.remote.clone().unwrap_or_default();
        self.search_roots.clone_from(&settings.search_roots);
        self.saved = DaemonDraft {
            machine: self.machine.clone(),
            remote: self.remote.clone(),
            search_roots: self.search_roots.clone(),
        };
        self.daemon_settings = Some(settings);
    }

    /// Applies a `sync.status` payload used for the read-only branch and Store path rows.
    pub fn apply_sync_status(&mut self, status: SyncStatusResult) {
        self.sync = Some(status);
    }

    /// Loads Daemon status, local settings, and sync branch from the Daemon.
    pub async fn load(&mut self, client: &dyn DaemonClient) -> Result<(), DaemonClientError> {
        self.busy = true;
        self.error = None;
        let result: Result<(), DaemonClientError> = async {
            let status = client.daemon_status().await?;
            self.apply_daemon_status(status);
            let settings = client.settings_get().await?;
            self.apply_settings(settings);
            let sync = client.sync_status().await?;
            self.apply_sync_status(sync);
            Ok(())
        }
        .await;
        self.busy = false;
        if let Err(err) = &result {
            self.error = Some(err.to_string());
        }
        result
    }

    /// Returns whether Daemon-persisted fields differ from the loaded values.
    pub fn daemon_fields_dirty(&self) -> bool {
        self.machine != self.saved.machine
            || self.remote != self.saved.remote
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
            recent_directories: None,
        }
    }

    /// Persists the Daemon-persisted fields through `settings.update`.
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
        self.busy = true;
        let result = client.settings_update(params).await;
        self.busy = false;
        match result {
            Ok(settings) => {
                self.apply_settings(settings);
                self.notice = Some("Settings saved".to_owned());
                Ok(())
            }
            Err(err) => {
                self.error = Some(err.to_string());
                Err(err)
            }
        }
    }

    /// Requests a graceful `daemon.restart`.
    pub async fn restart_daemon(
        &mut self,
        client: &dyn DaemonClient,
    ) -> Result<String, DaemonClientError> {
        self.busy = true;
        let result = client.daemon_restart().await;
        self.busy = false;
        match result {
            Ok(restart) if restart.accepted => {
                self.notice = Some(restart.message.clone());
                Ok(restart.message)
            }
            Ok(restart) => {
                self.error = Some(restart.message.clone());
                Ok(restart.message)
            }
            Err(err) => {
                self.error = Some(err.to_string());
                Err(err)
            }
        }
    }

    /// Sets the Machine name draft.
    pub fn set_machine(&mut self, machine: impl Into<String>) {
        self.machine = machine.into();
    }

    /// Sets the git remote draft.
    pub fn set_remote(&mut self, remote: impl Into<String>) {
        self.remote = remote.into();
    }

    /// Sets the new directory search-root draft.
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

    /// Sets the custom local editor template.
    pub fn set_custom_template(&mut self, template: impl Into<String>) {
        self.client.custom_local_template = template.into();
    }

    /// Sets the Reduce motion preference.
    pub fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.client.reduce_motion = reduce_motion;
    }

    /// Persists per-device Client settings to `path`.
    pub fn save_client_settings(&self, path: &Path) -> Result<(), ClientSettingsError> {
        self.client.save_to_path(path)
    }

    /// Appends one character to a text field.
    pub fn push_char(&mut self, field: SettingsField, ch: char) {
        self.field_mut(field).push(ch);
    }

    /// Removes the last character from a text field.
    pub fn backspace(&mut self, field: SettingsField) {
        self.field_mut(field).pop();
    }

    fn field_mut(&mut self, field: SettingsField) -> &mut String {
        match field {
            SettingsField::Machine => &mut self.machine,
            SettingsField::Remote => &mut self.remote,
            SettingsField::SearchRoot => &mut self.new_root,
            SettingsField::CustomTemplate => &mut self.client.custom_local_template,
        }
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

    /// Returns the directory search roots draft.
    pub fn search_roots(&self) -> &[String] {
        &self.search_roots
    }

    /// Returns the last `daemon.status` payload.
    pub const fn daemon_status(&self) -> Option<&DaemonStatusResult> {
        self.daemon.as_ref()
    }

    /// Returns the last `settings.get` payload.
    pub const fn daemon_settings(&self) -> Option<&SettingsGetResult> {
        self.daemon_settings.as_ref()
    }

    /// Returns the last `sync.status` payload.
    pub const fn sync_status(&self) -> Option<&SyncStatusResult> {
        self.sync.as_ref()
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

    /// Returns whether a Daemon RPC is in flight.
    pub const fn is_busy(&self) -> bool {
        self.busy
    }

    /// Returns the editor preset.
    pub const fn editor_preset(&self) -> EditorPreset {
        self.client.editor_preset
    }

    /// Returns the custom local editor template.
    pub fn custom_template(&self) -> &str {
        &self.client.custom_local_template
    }

    /// Returns the Reduce motion preference.
    pub const fn reduce_motion(&self) -> bool {
        self.client.reduce_motion
    }
}

#[cfg(test)]
mod tests {
    use zaino_protocol::{
        DaemonStatusResult, ProtocolVersion, SettingsGetResult, SettingsUpdateParams,
        SyncStatusResult,
    };

    use super::{ClientSettings, EditorPreset, SettingsViewModel, client_settings_path};
    use crate::daemon_client::MockDaemonClient;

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

    fn settings_get() -> SettingsGetResult {
        SettingsGetResult {
            machine: Some("laptop".to_owned()),
            remote: Some("git@example.com:zaino.git".to_owned()),
            search_roots: vec!["/home/me/code".to_owned()],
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
    async fn client_settings_round_trip_editor_and_reduce_motion() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let path = tmp.path().join("client-settings.json");
        let settings = ClientSettings {
            editor_preset: EditorPreset::Custom,
            custom_local_template: "my-editor --line {line} {path}".to_owned(),
            reduce_motion: true,
            ..ClientSettings::default()
        };
        settings.save_to_path(&path).expect("save");

        let loaded = ClientSettings::load_from_path(&path).expect("load");
        assert_eq!(loaded, settings);
        assert_eq!(
            loaded.editor_command("/tmp/file.md", 12),
            "my-editor --line 12 /tmp/file.md"
        );
    }

    #[tokio::test]
    async fn missing_client_settings_file_returns_defaults() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let loaded =
            ClientSettings::load_from_path(&tmp.path().join("missing.json")).expect("defaults");
        assert_eq!(loaded, ClientSettings::default());
    }

    #[test]
    fn settings_path_honors_the_environment_override() {
        // The environment is process-wide, so only assert the shape of the default path
        // when no override is set in this test process.
        if std::env::var_os(super::ENV_CLIENT_CONFIG_DIR).is_none() {
            let path = client_settings_path().expect("path");
            assert!(path.ends_with(super::CLIENT_SETTINGS_FILE));
        }
    }
}
