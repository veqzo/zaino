//! In-memory mock [`DaemonClient`] for headless Client tests.

use std::sync::Mutex;

use tokio::sync::broadcast;
use zaino_protocol::{
    ConfigListParams, ConfigListResult, ConfigReadParams, ConfigReadResult, DOMAIN_ERROR,
    DaemonCapabilities, DaemonRestartResult, DaemonStatusResult, InitializeResult,
    PackagesAddParams, PackagesAddResult, PackagesCheckUpdatesResult, PackagesDiscoverParams,
    PackagesDiscoverResult, PackagesListResult, PackagesRemoveParams, PackagesRemoveResult,
    PackagesUpdateParams, PackagesUpdateResult, ProtocolVersion, SettingsGetResult,
    SettingsUpdateParams, StoreEntrySummary, SyncRunResult, SyncStatusResult,
};

use super::{ClientFuture, DaemonClient, DaemonClientError, DaemonNotification};

#[derive(Debug, Clone, PartialEq)]
struct MockRpcError {
    message: String,
    data: Option<serde_json::Value>,
}

/// Deterministic in-memory mock implementing [`DaemonClient`].
#[derive(Debug)]
pub struct MockDaemonClient {
    notifications: broadcast::Sender<DaemonNotification>,
    status: Mutex<DaemonStatusResult>,
    config_entries: Mutex<ConfigListResult>,
    sync_status: Mutex<SyncStatusResult>,
    fail_initialize: Mutex<Option<String>>,
    packages: Mutex<PackagesListResult>,
    discover_result: Mutex<Result<PackagesDiscoverResult, String>>,
    add_result: Mutex<PackagesAddResult>,
    check_updates_result: Mutex<Result<PackagesCheckUpdatesResult, MockRpcError>>,
    update_result: Mutex<Result<PackagesUpdateResult, MockRpcError>>,
    remove_result: Mutex<Result<PackagesRemoveResult, MockRpcError>>,
    add_calls: Mutex<Vec<PackagesAddParams>>,
    update_calls: Mutex<Vec<PackagesUpdateParams>>,
    remove_calls: Mutex<Vec<PackagesRemoveParams>>,
    check_updates_calls: Mutex<usize>,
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
            fail_initialize: Mutex::new(None),
            packages: Mutex::new(PackagesListResult {
                packages: Vec::new(),
            }),
            discover_result: Mutex::new(Ok(PackagesDiscoverResult {
                repo: String::new(),
                commit: String::new(),
                skills: Vec::new(),
            })),
            add_result: Mutex::new(PackagesAddResult {
                name: String::new(),
                commit: String::new(),
                skills: Vec::new(),
                notices_path: String::new(),
            }),
            check_updates_result: Mutex::new(Ok(PackagesCheckUpdatesResult {
                packages: Vec::new(),
            })),
            update_result: Mutex::new(Ok(PackagesUpdateResult {
                outcomes: Vec::new(),
            })),
            remove_result: Mutex::new(Ok(PackagesRemoveResult {
                name: String::new(),
                removed_skills: Vec::new(),
            })),
            add_calls: Mutex::new(Vec::new()),
            update_calls: Mutex::new(Vec::new()),
            remove_calls: Mutex::new(Vec::new()),
            check_updates_calls: Mutex::new(0),
        }
    }

    /// Configures `initialize` to fail with `reason` (useful for testing Offline / Retry).
    pub fn set_offline(&self, reason: Option<String>) {
        if let Ok(mut guard) = self.fail_initialize.lock() {
            *guard = reason;
        }
    }

    /// Emits a notification to all subscribers.
    pub fn emit_notification(&self, notification: DaemonNotification) {
        drop(self.notifications.send(notification));
    }

    /// Replaces the `packages.list` result.
    pub fn set_packages(&self, packages: PackagesListResult) {
        if let Ok(mut guard) = self.packages.lock() {
            *guard = packages;
        }
    }

    /// Replaces the `config.list` entries used for skill token counts.
    pub fn set_config_entries(&self, entries: Vec<StoreEntrySummary>) {
        if let Ok(mut guard) = self.config_entries.lock() {
            guard.entries = entries;
        }
    }

    /// Sets the next `packages.discover` result.
    pub fn set_discover_result(&self, result: Result<PackagesDiscoverResult, String>) {
        if let Ok(mut guard) = self.discover_result.lock() {
            *guard = result;
        }
    }

    /// Sets the next `packages.add` result.
    pub fn set_add_result(&self, result: PackagesAddResult) {
        if let Ok(mut guard) = self.add_result.lock() {
            *guard = result;
        }
    }

    /// Sets the next `packages.check_updates` result.
    pub fn set_check_updates_result(&self, result: PackagesCheckUpdatesResult) {
        if let Ok(mut guard) = self.check_updates_result.lock() {
            *guard = Ok(result);
        }
    }

    /// Sets the next `packages.check_updates` error.
    pub fn set_check_updates_error(&self, message: impl Into<String>) {
        if let Ok(mut guard) = self.check_updates_result.lock() {
            *guard = Err(MockRpcError {
                message: message.into(),
                data: None,
            });
        }
    }

    /// Sets the next `packages.update` result.
    pub fn set_update_result(&self, result: PackagesUpdateResult) {
        if let Ok(mut guard) = self.update_result.lock() {
            *guard = Ok(result);
        }
    }

    /// Sets the next `packages.update` error with optional structured JSON-RPC data.
    pub fn set_update_error(&self, message: impl Into<String>, data: Option<serde_json::Value>) {
        if let Ok(mut guard) = self.update_result.lock() {
            *guard = Err(MockRpcError {
                message: message.into(),
                data,
            });
        }
    }

    /// Sets the next `packages.remove` result.
    pub fn set_remove_result(&self, result: PackagesRemoveResult) {
        if let Ok(mut guard) = self.remove_result.lock() {
            *guard = Ok(result);
        }
    }

    /// Sets the next `packages.remove` error.
    pub fn set_remove_error(&self, message: impl Into<String>) {
        if let Ok(mut guard) = self.remove_result.lock() {
            *guard = Err(MockRpcError {
                message: message.into(),
                data: None,
            });
        }
    }

    /// Returns the recorded `packages.add` calls.
    pub fn add_calls(&self) -> Vec<PackagesAddParams> {
        self.add_calls.lock().map_or_default(|guard| guard.clone())
    }

    /// Returns the recorded `packages.update` calls.
    pub fn update_calls(&self) -> Vec<PackagesUpdateParams> {
        self.update_calls
            .lock()
            .map_or_default(|guard| guard.clone())
    }

    /// Returns the recorded `packages.remove` calls.
    pub fn remove_calls(&self) -> Vec<PackagesRemoveParams> {
        self.remove_calls
            .lock()
            .map_or_default(|guard| guard.clone())
    }

    /// Returns how many `packages.check_updates` calls ran.
    pub fn check_updates_calls(&self) -> usize {
        self.check_updates_calls
            .lock()
            .map_or_default(|guard| *guard)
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
            Ok(ConfigReadResult {
                path: params.path,
                content: String::new(),
            })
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

    fn packages_list(&self) -> ClientFuture<'_, PackagesListResult> {
        Box::pin(async move {
            let guard = self
                .packages
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            Ok(guard.clone())
        })
    }

    fn packages_discover(
        &self,
        _params: PackagesDiscoverParams,
    ) -> ClientFuture<'_, PackagesDiscoverResult> {
        Box::pin(async move {
            let guard = self
                .discover_result
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            match guard.as_ref() {
                Ok(result) => Ok(result.clone()),
                Err(message) => Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: message.clone(),
                    data: None,
                }),
            }
        })
    }

    fn packages_add(&self, params: PackagesAddParams) -> ClientFuture<'_, PackagesAddResult> {
        Box::pin(async move {
            if let Ok(mut calls) = self.add_calls.lock() {
                calls.push(params);
            }
            let guard = self
                .add_result
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            Ok(guard.clone())
        })
    }

    fn packages_check_updates(&self) -> ClientFuture<'_, PackagesCheckUpdatesResult> {
        Box::pin(async move {
            if let Ok(mut calls) = self.check_updates_calls.lock() {
                *calls += 1;
            }
            let guard =
                self.check_updates_result
                    .lock()
                    .map_err(|_| DaemonClientError::Transport {
                        detail: "mock lock poisoned".to_owned(),
                    })?;
            match guard.as_ref() {
                Ok(result) => Ok(result.clone()),
                Err(err) => Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: err.message.clone(),
                    data: err.data.clone(),
                }),
            }
        })
    }

    fn packages_update(
        &self,
        params: PackagesUpdateParams,
    ) -> ClientFuture<'_, PackagesUpdateResult> {
        Box::pin(async move {
            if let Ok(mut calls) = self.update_calls.lock() {
                calls.push(params);
            }
            let guard = self
                .update_result
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            match guard.as_ref() {
                Ok(result) => Ok(result.clone()),
                Err(err) => Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: err.message.clone(),
                    data: err.data.clone(),
                }),
            }
        })
    }

    fn packages_remove(
        &self,
        params: PackagesRemoveParams,
    ) -> ClientFuture<'_, PackagesRemoveResult> {
        Box::pin(async move {
            if let Ok(mut calls) = self.remove_calls.lock() {
                calls.push(params);
            }
            let guard = self
                .remove_result
                .lock()
                .map_err(|_| DaemonClientError::Transport {
                    detail: "mock lock poisoned".to_owned(),
                })?;
            match guard.as_ref() {
                Ok(result) => Ok(result.clone()),
                Err(err) => Err(DaemonClientError::Rpc {
                    code: DOMAIN_ERROR,
                    message: err.message.clone(),
                    data: err.data.clone(),
                }),
            }
        })
    }

    fn subscribe_notifications(&self) -> broadcast::Receiver<DaemonNotification> {
        self.notifications.subscribe()
    }
}
