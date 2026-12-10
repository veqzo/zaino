//! In-memory mock [`DaemonClient`] for headless Client tests.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::broadcast;
use zaino_protocol::{
    ConfigListParams, ConfigListResult, ConfigReadParams, ConfigReadResult, DaemonCapabilities,
    DaemonRestartResult, DaemonStatusResult, InitializeResult, ProtocolVersion, SettingsGetResult,
    SettingsUpdateParams, SyncRunResult, SyncStatusResult,
};

use super::{ClientFuture, DaemonClient, DaemonClientError, DaemonNotification};

#[derive(Debug, Clone)]
enum MockSyncRun {
    Ok(SyncRunResult),
    Err {
        code: i32,
        message: String,
        data: Option<serde_json::Value>,
    },
}

/// Deterministic in-memory mock implementing [`DaemonClient`].
#[derive(Debug)]
pub struct MockDaemonClient {
    notifications: broadcast::Sender<DaemonNotification>,
    status: Mutex<DaemonStatusResult>,
    config_entries: Mutex<ConfigListResult>,
    sync_status: Mutex<SyncStatusResult>,
    sync_run: Mutex<MockSyncRun>,
    settings: Mutex<SettingsGetResult>,
    last_settings_update: Mutex<Option<SettingsUpdateParams>>,
    fail_initialize: Mutex<Option<String>>,
    restart_accepted: Mutex<bool>,
    sync_status_calls: AtomicUsize,
    sync_run_calls: AtomicUsize,
    settings_update_calls: AtomicUsize,
    restart_calls: AtomicUsize,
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
            sync_status: Mutex::new(SyncStatusResult {
                initialized: false,
                remote: None,
                branch: None,
                dirty: false,
                ahead: 0,
                behind: 0,
                state: "uninitialized".to_owned(),
            }),
            sync_run: Mutex::new(MockSyncRun::Ok(SyncRunResult {
                committed: false,
                rebased: false,
                pushed: false,
                generated_files: 0,
                message: "mock sync complete".to_owned(),
            })),
            settings: Mutex::new(SettingsGetResult {
                machine: Some("mock-machine".to_owned()),
                remote: None,
                search_roots: Vec::new(),
                recent_directories: Vec::new(),
            }),
            last_settings_update: Mutex::new(None),
            fail_initialize: Mutex::new(None),
            restart_accepted: Mutex::new(true),
            sync_status_calls: AtomicUsize::new(0),
            sync_run_calls: AtomicUsize::new(0),
            settings_update_calls: AtomicUsize::new(0),
            restart_calls: AtomicUsize::new(0),
        }
    }

    /// Configures `initialize` to fail with `reason` (useful for testing Offline / Retry).
    pub fn set_offline(&self, reason: Option<String>) {
        if let Ok(mut guard) = self.fail_initialize.lock() {
            *guard = reason;
        }
    }

    /// Replaces the payload returned by `sync.status`.
    pub fn set_sync_status(&self, status: SyncStatusResult) {
        if let Ok(mut guard) = self.sync_status.lock() {
            *guard = status;
        }
    }

    /// Replaces the successful payload returned by `sync.run`.
    pub fn set_sync_run_ok(&self, result: SyncRunResult) {
        if let Ok(mut guard) = self.sync_run.lock() {
            *guard = MockSyncRun::Ok(result);
        }
    }

    /// Makes `sync.run` return a JSON-RPC error with `code` and `message`.
    pub fn fail_sync_run(&self, code: i32, message: impl Into<String>) {
        if let Ok(mut guard) = self.sync_run.lock() {
            *guard = MockSyncRun::Err {
                code,
                message: message.into(),
                data: None,
            };
        }
    }

    /// Makes `sync.run` return the structured rebase-conflict error.
    pub fn fail_sync_run_conflict(&self, files: &[&str]) {
        if let Ok(mut guard) = self.sync_run.lock() {
            *guard = MockSyncRun::Err {
                code: zaino_protocol::SYNC_CONFLICT,
                message: "sync aborted due to rebase conflict".to_owned(),
                data: Some(serde_json::json!({ "files": files })),
            };
        }
    }

    /// Makes `sync.run` return the structured remote-unreachable error.
    pub fn fail_sync_run_remote(&self, remote: &str, detail: &str) {
        if let Ok(mut guard) = self.sync_run.lock() {
            *guard = MockSyncRun::Err {
                code: zaino_protocol::SYNC_REMOTE_UNREACHABLE,
                message: "git remote is unreachable".to_owned(),
                data: Some(serde_json::json!({
                    "remote": remote,
                    "detail": detail,
                })),
            };
        }
    }

    /// Replaces the payload returned by `daemon.status`.
    pub fn set_daemon_status(&self, status: DaemonStatusResult) {
        if let Ok(mut guard) = self.status.lock() {
            *guard = status;
        }
    }

    /// Sets whether `daemon.restart` reports `accepted`.
    pub fn set_restart_accepted(&self, accepted: bool) {
        if let Ok(mut guard) = self.restart_accepted.lock() {
            *guard = accepted;
        }
    }

    /// Replaces the payload returned by `settings.get`.
    pub fn set_settings(&self, settings: SettingsGetResult) {
        if let Ok(mut guard) = self.settings.lock() {
            *guard = settings;
        }
    }

    /// Returns the last `settings.update` parameters, if any.
    pub fn last_settings_update(&self) -> Option<SettingsUpdateParams> {
        self.last_settings_update
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    /// Returns the current Machine-local settings payload.
    pub fn settings(&self) -> Option<SettingsGetResult> {
        self.settings.lock().ok().map(|guard| guard.clone())
    }

    /// Returns how many times `sync.status` was called.
    pub fn sync_status_count(&self) -> usize {
        self.sync_status_calls.load(Ordering::SeqCst)
    }

    /// Returns how many times `sync.run` was called.
    pub fn sync_run_count(&self) -> usize {
        self.sync_run_calls.load(Ordering::SeqCst)
    }

    /// Returns how many times `settings.update` was called.
    pub fn settings_update_count(&self) -> usize {
        self.settings_update_calls.load(Ordering::SeqCst)
    }

    /// Returns how many times `daemon.restart` was called.
    pub fn restart_count(&self) -> usize {
        self.restart_calls.load(Ordering::SeqCst)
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
            self.restart_calls.fetch_add(1, Ordering::SeqCst);
            let accepted = self.restart_accepted.lock().is_ok_and(|guard| *guard);
            Ok(DaemonRestartResult {
                accepted,
                message: if accepted {
                    "mock restart accepted".to_owned()
                } else {
                    "mock restart rejected".to_owned()
                },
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
            Ok(ConfigReadResult {
                path: params.path,
                content: String::new(),
            })
        })
    }

    fn sync_status(&self) -> ClientFuture<'_, SyncStatusResult> {
        Box::pin(async move {
            self.sync_status_calls.fetch_add(1, Ordering::SeqCst);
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
            self.sync_run_calls.fetch_add(1, Ordering::SeqCst);
            let guard = self
                .sync_run
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            match guard.clone() {
                MockSyncRun::Ok(result) => Ok(result),
                MockSyncRun::Err {
                    code,
                    message,
                    data,
                } => Err(DaemonClientError::Rpc {
                    code,
                    message,
                    data,
                }),
            }
        })
    }

    fn settings_get(&self) -> ClientFuture<'_, SettingsGetResult> {
        Box::pin(async move {
            let guard = self
                .settings
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            Ok(guard.clone())
        })
    }

    fn settings_update(&self, params: SettingsUpdateParams) -> ClientFuture<'_, SettingsGetResult> {
        Box::pin(async move {
            self.settings_update_calls.fetch_add(1, Ordering::SeqCst);
            if let Ok(mut guard) = self.last_settings_update.lock() {
                *guard = Some(params.clone());
            }
            let mut guard = self
                .settings
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            if let Some(machine) = params.machine {
                guard.machine = Some(machine);
            }
            if let Some(remote) = params.remote {
                guard.remote = remote;
            }
            if let Some(search_roots) = params.search_roots {
                guard.search_roots = search_roots;
            }
            if let Some(recent_directories) = params.recent_directories {
                guard.recent_directories = recent_directories;
            }
            Ok(guard.clone())
        })
    }

    fn subscribe_notifications(&self) -> broadcast::Receiver<DaemonNotification> {
        self.notifications.subscribe()
    }
}
