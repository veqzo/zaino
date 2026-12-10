//! In-memory mock [`DaemonClient`] for headless Client tests.

use std::collections::HashMap;
use std::sync::Mutex;

use tokio::sync::broadcast;
use zaino_protocol::{
    ConfigAdoptParams, ConfigAdoptResult, ConfigListParams, ConfigListResult, ConfigReadParams,
    ConfigReadResult, ConfigRegenerateParams, ConfigRegenerateResult, DaemonCapabilities,
    DaemonRestartResult, DaemonStatusResult, InitializeResult, ProtocolVersion, SettingsGetResult,
    SettingsUpdateParams, SyncRunResult, SyncStatusResult,
};

use super::{ClientFuture, DaemonClient, DaemonClientError, DaemonNotification};

/// Deterministic in-memory mock implementing [`DaemonClient`].
#[derive(Debug)]
pub struct MockDaemonClient {
    notifications: broadcast::Sender<DaemonNotification>,
    status: Mutex<DaemonStatusResult>,
    config_entries: Mutex<ConfigListResult>,
    config_contents: Mutex<HashMap<String, String>>,
    adopt_calls: Mutex<Vec<ConfigAdoptParams>>,
    regenerate_calls: Mutex<Vec<ConfigRegenerateParams>>,
    regenerate_result: Mutex<ConfigRegenerateResult>,
    sync_status: Mutex<SyncStatusResult>,
    fail_initialize: Mutex<Option<String>>,
}

impl Default for MockDaemonClient {
    fn default() -> Self {
        Self::new()
    }
}

impl MockDaemonClient {
    /// Creates a healthy mock client with empty Store entries and unconfigured sync.
    pub fn new() -> Self {
        let (notifications, _) = broadcast::channel(32);
        Self {
            notifications,
            status: Mutex::new(DaemonStatusResult {
                version: "0.1.0-mock".to_owned(),
                protocol_version: ProtocolVersion::CURRENT,
                machine: Some("mock-machine".to_owned()),
                store_root: "/tmp/.zaino".to_owned(),
                config_dir: "/tmp/zaino-config".to_owned(),
                data_dir: "/tmp/zaino-data".to_owned(),
                remote: None,
                supported_harnesses: Vec::new(),
            }),
            config_entries: Mutex::new(ConfigListResult {
                entries: Vec::new(),
            }),
            config_contents: Mutex::new(HashMap::new()),
            adopt_calls: Mutex::new(Vec::new()),
            regenerate_calls: Mutex::new(Vec::new()),
            regenerate_result: Mutex::new(ConfigRegenerateResult {
                machine: "mock-machine".to_owned(),
                written_files: Vec::new(),
                removed_files: Vec::new(),
                skipped_drifted: Vec::new(),
                warnings: Vec::new(),
                entry_errors: Vec::new(),
            }),
            sync_status: Mutex::new(SyncStatusResult {
                initialized: false,
                remote: None,
                branch: None,
                dirty: false,
                ahead: 0,
                behind: 0,
                state: "uninitialized".to_owned(),
            }),
            fail_initialize: Mutex::new(None),
        }
    }

    /// Configures `initialize` to fail with `reason` (useful for testing Offline / Retry).
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_offline(&self, reason: Option<String>) {
        *self.fail_initialize.lock().expect("mock lock") = reason;
    }

    /// Replaces the entries returned by `config.list`.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_config_entries(&self, entries: ConfigListResult) {
        *self.config_entries.lock().expect("mock lock") = entries;
    }

    /// Sets the content returned by `config.read` for `path`.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_file_content(&self, path: impl Into<String>, content: impl Into<String>) {
        drop(
            self.config_contents
                .lock()
                .expect("mock lock")
                .insert(path.into(), content.into()),
        );
    }

    /// Replaces the result returned by `config.regenerate`.
    #[expect(clippy::expect_used, reason = "a poisoned mock lock is a test bug")]
    pub fn set_regenerate_result(&self, result: ConfigRegenerateResult) {
        *self.regenerate_result.lock().expect("mock lock") = result;
    }

    /// Returns every `config.adopt` call received so far.
    pub fn adopt_calls(&self) -> Vec<ConfigAdoptParams> {
        self.adopt_calls
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }

    /// Returns every `config.regenerate` call received so far.
    pub fn regenerate_calls(&self) -> Vec<ConfigRegenerateParams> {
        self.regenerate_calls
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }

    /// Emits a notification to all subscribers.
    pub fn emit_notification(&self, notification: DaemonNotification) {
        drop(self.notifications.send(notification));
    }
}

impl DaemonClient for MockDaemonClient {
    fn initialize(&self) -> ClientFuture<'_, InitializeResult> {
        Box::pin(async move {
            if let Ok(guard) = self.fail_initialize.lock()
                && let Some(reason) = guard.as_ref()
            {
                return Err(DaemonClientError::Connect {
                    url: "ws://127.0.0.1:7432".to_owned(),
                    detail: reason.clone(),
                });
            }
            Ok(InitializeResult {
                protocol_version: ProtocolVersion::CURRENT,
                daemon_version: "0.1.0-mock".to_owned(),
                machine: Some("mock-machine".to_owned()),
                capabilities: DaemonCapabilities {
                    live_notifications: true,
                    agent_config: true,
                    skill_packages: true,
                    store_sync: true,
                    supported_harnesses: Vec::new(),
                },
            })
        })
    }

    fn daemon_status(&self) -> ClientFuture<'_, DaemonStatusResult> {
        Box::pin(async move {
            let guard = self
                .status
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            Ok(guard.clone())
        })
    }

    fn daemon_restart(&self) -> ClientFuture<'_, DaemonRestartResult> {
        Box::pin(async move {
            Ok(DaemonRestartResult {
                accepted: true,
                message: "mock restart accepted".to_owned(),
            })
        })
    }

    fn config_list(&self, _params: ConfigListParams) -> ClientFuture<'_, ConfigListResult> {
        Box::pin(async move {
            let guard = self
                .config_entries
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            Ok(guard.clone())
        })
    }

    fn config_read(&self, params: ConfigReadParams) -> ClientFuture<'_, ConfigReadResult> {
        Box::pin(async move {
            let content = self
                .config_contents
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .get(&params.path)
                .cloned()
                .unwrap_or_default();
            Ok(ConfigReadResult {
                path: params.path,
                content,
            })
        })
    }

    fn config_adopt(&self, params: ConfigAdoptParams) -> ClientFuture<'_, ConfigAdoptResult> {
        Box::pin(async move {
            self.adopt_calls
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .push(params.clone());
            Ok(ConfigAdoptResult {
                store_path: params.store_path,
                bytes_written: 0,
            })
        })
    }

    fn config_regenerate(
        &self,
        params: ConfigRegenerateParams,
    ) -> ClientFuture<'_, ConfigRegenerateResult> {
        Box::pin(async move {
            self.regenerate_calls
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?
                .push(params);
            let guard =
                self.regenerate_result
                    .lock()
                    .map_err(|_| DaemonClientError::Transport {
                        detail: "mock lock poisoned".to_owned(),
                    })?;
            Ok(guard.clone())
        })
    }

    fn sync_status(&self) -> ClientFuture<'_, SyncStatusResult> {
        Box::pin(async move {
            let guard = self
                .sync_status
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            Ok(guard.clone())
        })
    }

    fn sync_run(&self) -> ClientFuture<'_, SyncRunResult> {
        Box::pin(async move {
            Ok(SyncRunResult {
                committed: false,
                rebased: false,
                pushed: false,
                generated_files: 0,
                message: "mock sync complete".to_owned(),
            })
        })
    }

    fn settings_get(&self) -> ClientFuture<'_, SettingsGetResult> {
        Box::pin(async move {
            Ok(SettingsGetResult {
                machine: Some("mock-machine".to_owned()),
                remote: None,
                search_roots: Vec::new(),
                recent_directories: Vec::new(),
            })
        })
    }

    fn settings_update(&self, params: SettingsUpdateParams) -> ClientFuture<'_, SettingsGetResult> {
        Box::pin(async move {
            Ok(SettingsGetResult {
                machine: params.machine.or_else(|| Some("mock-machine".to_owned())),
                remote: params.remote.flatten(),
                search_roots: params.search_roots.unwrap_or_default(),
                recent_directories: params.recent_directories.unwrap_or_default(),
            })
        })
    }

    fn subscribe_notifications(&self) -> broadcast::Receiver<DaemonNotification> {
        self.notifications.subscribe()
    }
}
