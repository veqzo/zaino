//! Settings page (`DESIGN.md` §4.9, §15.4).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, EventEmitter, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

use crate::daemon_client::{DaemonClient, DaemonClientError, RtkAction};
use crate::model::settings::UiScale;
use crate::model::workspaces::DaemonId;

#[derive(Default)]
struct ApprovalRefresh {
    timer: Option<gpui::Task<()>>,
    #[cfg(test)]
    renders: usize,
    #[cfg(test)]
    requests: usize,
    busy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingWorkspaceConfirm {
    daemon: DaemonId,
    path: String,
    common_dir: String,
    git_dir: String,
    reason: String,
    matches_workspace: Option<zaino_protocol::MatchingWorkspaceRef>,
}

struct WorkspaceConfirmDisplayLines {
    matches_workspace: Option<String>,
    path: String,
    common_dir: String,
}

fn workspace_confirm_display_lines(
    pending: &PendingWorkspaceConfirm,
) -> WorkspaceConfirmDisplayLines {
    let matches_workspace = pending.matches_workspace.as_ref().map(|mw| {
        let name = std::path::Path::new(&mw.path)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or(&mw.id);
        format!(
            "Belongs to Workspace {} ({})",
            zaino_protocol::escape_terminal_text(name),
            zaino_protocol::escape_terminal_text(&mw.path)
        )
    });
    WorkspaceConfirmDisplayLines {
        matches_workspace,
        path: format!(
            "Path: {}",
            zaino_protocol::escape_terminal_text(&pending.path)
        ),
        common_dir: format!(
            "Common dir: {}",
            zaino_protocol::escape_terminal_text(&pending.common_dir)
        ),
    }
}

enum RtkView {
    Pending(&'static str),
    Ready(zaino_protocol::RtkStatus),
    Confirm,
    Failed(String),
}
use crate::editor;
use crate::model::{
    ClientSaveQueue, ClientSettings, EditorPreset, SaveFinish, SaveStart, SettingsField,
    SettingsViewModel,
};
use crate::theme::{colors, layout};
use zaino_protocol::escape_terminal_text;

mod render;

/// Text and item the shell shows in the hold-to-delete overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HoldDeleteRequest {
    pub(crate) title: String,
    pub(crate) explanation: String,
    pub(crate) item_name: String,
    pub(crate) branch: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ArchiveFlow {
    workspace_id: String,
    path: String,
    name: String,
    branch: String,
    force: bool,
}

/// What the Settings page shows after a refused, cancelled or failed archive.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ArchiveFeedback {
    workspace_id: String,
    text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ScriptFinished {
    exit_code: Option<i32>,
    error: Option<String>,
}

/// Finished script runs kept on the page. Running ones are always kept.
const FINISHED_SCRIPT_RUNS: usize = 5;

#[derive(Debug, Clone)]
struct ScriptRunView {
    operation_id: String,
    workspace_id: String,
    script: zaino_protocol::WorkspaceScript,
    output: String,
    finished: Option<ScriptFinished>,
    cancel_requested: bool,
    cancel_error: Option<String>,
    /// Scroll position of the output box.
    scroll: gpui::ScrollHandle,
}

/// Events sent from the Settings page to the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SettingsEvent {
    Destinations(Vec<crate::model::settings::RemoteDaemon>),
    /// The Daemon accepted `daemon.restart`; reconnect when the transport closes.
    RestartAccepted,
    /// A short result toast.
    Toast {
        /// Toast text.
        text: String,
        /// Whether the toast reports an error.
        is_error: bool,
    },
    /// Per-device Client settings changed; the shell re-reads them on render.
    ClientSettingsChanged,
    /// Show or replace the shell's hold-to-delete dialog.
    HoldDelete(HoldDeleteRequest),
    /// Dismiss the shell's hold-to-delete dialog.
    CloseHoldDelete,
    /// The Daemon archived a worktree Workspace; update the sidebar and tabs.
    WorkspaceArchived {
        /// Archived Workspace identifier.
        workspace_id: String,
        /// Display name used in the toast.
        name: String,
    },
}

impl EventEmitter<SettingsEvent> for SettingsPage {}

/// Focus handles for the editable Settings text fields.
pub(crate) struct SettingsFocus {
    machine: FocusHandle,
    remote: FocusHandle,
    search_root: FocusHandle,
    workspace_path: FocusHandle,
    custom_template: FocusHandle,
    remote_template: FocusHandle,
}

impl SettingsFocus {
    fn new(cx: &mut Context<SettingsPage>) -> Self {
        Self {
            machine: cx.focus_handle().tab_stop(true),
            remote: cx.focus_handle().tab_stop(true),
            search_root: cx.focus_handle().tab_stop(true),
            workspace_path: cx.focus_handle().tab_stop(true),
            custom_template: cx.focus_handle().tab_stop(true),
            remote_template: cx.focus_handle().tab_stop(true),
        }
    }

    fn handle(&self, field: SettingsField) -> &FocusHandle {
        match field {
            SettingsField::Machine => &self.machine,
            SettingsField::Remote => &self.remote,
            SettingsField::SearchRoot => &self.search_root,
            SettingsField::WorkspacePath => &self.workspace_path,
            SettingsField::RemoteTemplate => &self.remote_template,
            SettingsField::CustomTemplate => &self.custom_template,
        }
    }

    fn focused(&self, window: &Window) -> Option<SettingsField> {
        [
            SettingsField::Machine,
            SettingsField::Remote,
            SettingsField::SearchRoot,
            SettingsField::WorkspacePath,
            SettingsField::CustomTemplate,
            SettingsField::RemoteTemplate,
        ]
        .into_iter()
        .find(|&field| self.handle(field).is_focused(window))
    }
}

/// GPUI entity that owns the Settings view model and its local text-field focus.
#[expect(
    clippy::struct_excessive_bools,
    reason = "Settings page holds independent device and request busy flags"
)]
pub(crate) struct SettingsPage {
    pub(crate) host_paths: Option<Arc<std::collections::BTreeMap<String, String>>>,
    // The Local page owns the device settings and serializes all writes.
    local: Option<gpui::Entity<Self>>,
    pub(crate) connections: Option<gpui::Entity<crate::ui::shell::daemons::Connections>>,
    progress_subscriptions: Vec<gpui::Subscription>,
    rt: Arc<Runtime>,
    model: SettingsViewModel,
    focus: SettingsFocus,
    client: Option<Arc<dyn DaemonClient>>,
    settings_path: Option<PathBuf>,
    client_settings_writable: bool,
    busy: bool,
    daemon: DaemonId,
    workspace_add_seq: u64,
    workspace_add_busy: bool,
    workspace_confirm: Option<PendingWorkspaceConfirm>,
    archive: Option<ArchiveFlow>,
    archive_busy: bool,
    archive_seq: u64,
    archive_feedback: Option<ArchiveFeedback>,
    /// One entry per script operation, oldest first.
    script_runs: Vec<ScriptRunView>,
    approval_refresh: ApprovalRefresh,
    scripts: Option<Vec<zaino_protocol::PendingApproval>>,
    rtk: RtkView,
    rtk_status: Option<tokio::task::AbortHandle>,
    save_queue: ClientSaveQueue,
}

impl Drop for SettingsPage {
    fn drop(&mut self) {
        self.cancel_rtk_status();
    }
}

impl SettingsPage {
    pub(crate) fn set_connections(
        &mut self,
        connections: gpui::Entity<crate::ui::shell::daemons::Connections>,
        pages: &[gpui::Entity<Self>],
        cx: &mut Context<Self>,
    ) {
        self.progress_subscriptions.clear();
        self.progress_subscriptions
            .push(cx.observe(&connections, |_, _, cx| cx.notify()));
        // Pages survive disconnects. Keep their subscriptions until the group changes.
        // Listen for settings events only, so sibling redraws cannot notify each other.
        for sibling in pages {
            if sibling != &cx.entity() {
                self.progress_subscriptions
                    .push(cx.subscribe(sibling, |_, _, event, cx| {
                        if matches!(event, SettingsEvent::ClientSettingsChanged) {
                            cx.notify();
                        }
                    }));
            }
        }
        self.connections = Some(connections);
        cx.notify();
    }

    pub(crate) fn for_remote(
        local: &gpui::Entity<Self>,
        daemon: DaemonId,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(local, |page, local, cx| {
            page.sync_client_settings(local.read(cx));
            cx.notify();
        })
        .detach();
        let mut page = Self::build(local.read(cx).rt.clone(), None, cx);
        page.daemon = daemon;
        page.local = Some(local.clone());
        page.sync_client_settings(local.read(cx));
        page
    }

    fn sync_client_settings(&mut self, local: &Self) {
        self.client_settings_writable = local.client_settings_writable;
        self.model
            .set_client_settings(local.model.client_settings().clone());
    }

    pub(crate) fn cancel_rtk_status(&mut self) {
        if let Some(task) = self.rtk_status.take() {
            task.abort();
        }
    }

    /// Creates the Settings page and loads per-device Client settings off the UI thread.
    pub fn new(rt: Arc<Runtime>, settings_path: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let mut page = Self::build(rt, settings_path, cx);
        page.load_client_settings(cx);
        page
    }

    /// Mock shells use defaults and never load or save the developer's preferences.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn in_memory(rt: Arc<Runtime>, cx: &mut Context<Self>) -> Self {
        Self::build(rt, None, cx)
    }

    fn build(rt: Arc<Runtime>, settings_path: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let mut model = SettingsViewModel::new(ClientSettings::default());
        model.client.publish(cx);
        cx.observe_self(|page, cx| page.model.client.publish(cx))
            .detach();
        Self {
            local: None,
            host_paths: None,
            connections: None,
            progress_subscriptions: Vec::new(),
            rt,
            model,
            focus: SettingsFocus::new(cx),
            client: None,
            settings_path,
            client_settings_writable: false,
            busy: false,
            daemon: DaemonId::default(),
            workspace_add_seq: 0,
            workspace_add_busy: false,
            workspace_confirm: None,
            archive: None,
            archive_busy: false,
            archive_seq: 0,
            archive_feedback: None,
            script_runs: Vec::new(),
            rtk: RtkView::Pending("Disconnected"),
            approval_refresh: ApprovalRefresh::default(),
            scripts: None,
            rtk_status: None,
            save_queue: ClientSaveQueue::default(),
        }
    }

    /// Returns the Reduce motion preference loaded from local Client settings.
    pub fn reduce_motion(&self) -> bool {
        self.model.reduce_motion()
    }

    /// Returns whether a notice is currently displayed.
    pub(crate) fn has_notice(&self) -> bool {
        self.model.notice().is_some()
    }

    /// Clears a stale notice after the developer leaves the Settings page.
    pub(crate) fn leave_settings(&mut self) {
        self.model.clear_notice();
    }

    /// Whether the initial local Client settings load has completed.
    #[cfg(test)]
    pub(crate) fn client_settings_loaded(&self) -> bool {
        self.settings_path.is_none()
            || self.client_settings_writable
            || self.model.error().is_some()
    }

    /// Sets Reduce motion without writing the per-device settings file during tests.
    #[cfg(test)]
    pub(crate) fn set_reduce_motion_for_test(
        &mut self,
        reduce_motion: bool,
        cx: &mut Context<Self>,
    ) {
        self.model.set_reduce_motion(reduce_motion);
        cx.set_reduce_motion(reduce_motion);
        cx.notify();
    }

    /// Returns whether sidebar Session rows show the Session Progress line.
    pub fn show_session_progress_in_sidebar(&self) -> bool {
        self.model.show_session_progress_in_sidebar()
    }

    /// Applies the sidebar Session Progress setting and notifies the shell.
    pub(crate) fn set_show_session_progress_in_sidebar(
        &mut self,
        show: bool,
        cx: &mut Context<Self>,
    ) {
        self.model.set_show_session_progress_in_sidebar(show);
        cx.emit(SettingsEvent::ClientSettingsChanged);
        cx.notify();
    }

    pub(crate) fn editor(&self) -> editor::Editor {
        editor::Editor::new(
            self.model.client_settings(),
            self.daemon.0.clone(),
            self.host_paths.clone(),
        )
    }

    /// Connects the page to the Daemon and loads its values.
    pub fn connect(&mut self, client: Arc<dyn DaemonClient>, cx: &mut Context<Self>) {
        self.approval_refresh.timer = None;
        self.approval_refresh.busy = false;
        self.scripts = None;
        self.workspace_confirm = None;
        self.workspace_add_busy = false;
        self.workspace_add_seq = self.workspace_add_seq.wrapping_add(1);
        self.archive = None;
        self.archive_busy = false;
        self.archive_seq = self.archive_seq.wrapping_add(1);
        self.archive_feedback = None;
        self.script_runs.clear();
        self.client = Some(client);
        self.run_rtk(RtkAction::Status, cx);
        self.reload(cx);
    }

    /// Applies a `sync.status` payload to the read-only branch row.
    pub fn apply_sync_status(
        &mut self,
        status: zaino_protocol::SyncStatusResult,
        cx: &mut Context<Self>,
    ) {
        self.model.apply_sync_status(status);
        cx.notify();
    }

    fn request_rtk_install(&mut self, cx: &mut Context<Self>) {
        self.model.clear_status();
        self.rtk = RtkView::Confirm;
        cx.notify();
    }

    fn confirm_rtk_install(&mut self, cx: &mut Context<Self>) {
        if matches!(self.rtk, RtkView::Confirm) {
            self.model.clear_status();
            self.run_rtk(RtkAction::InstallConfirmed, cx);
        }
    }

    fn review_scripts(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.approval_refresh.busy {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.model.clear_status();
        let target = client.clone();
        self.approval_refresh.busy = true;
        #[cfg(test)]
        {
            self.approval_refresh.requests += 1;
        }
        let task = self.rt.spawn(async move {
            let response = target.approve(id.iter().cloned().collect()).await;
            if id.is_some() && response.is_err() {
                // A stale ID must never be retried with its replacement.
                (target.approve(Vec::new()).await, true)
            } else {
                (response, false)
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            drop(this.update(cx, |page, cx| {
                if !page
                    .client
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &client))
                {
                    return;
                }
                page.approval_refresh.busy = false;
                let (pending, failed) = if let Ok((Ok(response), rejected)) = result {
                    (Some(response.pending_approvals), rejected)
                } else {
                    (None, true)
                };
                if page.scripts != pending {
                    page.scripts = pending;
                    cx.notify();
                }
                if failed {
                    cx.emit(SettingsEvent::Toast {
                        text: "Cannot confirm approvals. Review the pending entries again.".into(),
                        is_error: true,
                    });
                }
            }));
        })
        .detach();
    }

    fn run_rtk(&mut self, action: RtkAction, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.model.clear_status();
        self.rtk = RtkView::Pending(match action {
            RtkAction::Status => "Checking RTK…",
            RtkAction::InstallConfirmed => "Installing RTK…",
            RtkAction::Wire => "Adding Store hooks…",
        });
        cx.notify();
        let target = client.clone();
        self.cancel_rtk_status();
        let task = self.rt.spawn(async move { target.rtk(action).await });
        let request = task.id();
        if action == RtkAction::Status {
            self.rtk_status = Some(task.abort_handle());
        }
        cx.spawn(async move |this, cx| {
            let result = task.await;
            if result
                .as_ref()
                .is_err_and(tokio::task::JoinError::is_cancelled)
            {
                return;
            }
            drop(this.update(cx, |page, cx| {
                if !page
                    .client
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &client))
                {
                    return;
                }
                // A finished task can still have a queued GPUI callback after abort.
                if action == RtkAction::Status
                    && page
                        .rtk_status
                        .as_ref()
                        .is_none_or(|active| active.id() != request)
                {
                    return;
                }
                page.rtk = match result {
                    Ok(Ok(status)) => RtkView::Ready(status),
                    Ok(Err(err)) => RtkView::Failed(err.to_string()),
                    Err(err) => RtkView::Failed(err.to_string()),
                };
                cx.notify();
            }));
        })
        .detach();
    }

    fn load_client_settings(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.settings_path.clone() else {
            self.model
                .set_error("could not resolve the Client settings directory");
            return;
        };
        let (tx, rx) = oneshot::channel();
        self.rt.spawn(async move {
            let result = tokio::task::spawn_blocking(move || ClientSettings::load_from_path(&path))
                .await
                .map_err(|err| format!("Client settings task failed: {err}"))
                .and_then(|result| result.map_err(|err| err.to_string()));
            drop(tx.send(result));
        });
        cx.spawn(async move |this, cx| {
            let result = match rx.await {
                Ok(result) => result,
                Err(_) => Err("Client settings task stopped unexpectedly".to_owned()),
            };
            drop(this.update(cx, |page, cx| {
                match result {
                    Ok(settings) => {
                        page.client_settings_writable = true;
                        if settings.reduce_motion {
                            cx.set_reduce_motion(true);
                        }
                        if page.connections.is_some() && !settings.daemons.is_empty() {
                            cx.emit(SettingsEvent::Destinations(settings.daemons.clone()));
                        }
                        page.model.set_client_settings(settings);
                        cx.emit(SettingsEvent::ClientSettingsChanged);
                    }
                    Err(error) => {
                        tracing::warn!(error, "failed to load Client settings");
                        page.client_settings_writable = false;
                        page.model.set_error(error.clone());
                        Self::emit_toast(format!("Client settings: {error}"), true, cx);
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    // Publish edits before debouncing so another page sees pending template edits too.
    fn forward_client_edit(
        &self,
        save: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(local) = &self.local else {
            return false;
        };
        let before = local.read(cx).model.show_session_progress_in_sidebar();
        let scale = local.read(cx).ui_scale();
        local.update(cx, |page, cx| {
            page.model
                .set_client_settings(self.model.client_settings().clone());
            save(page, cx);
            if page.ui_scale() != scale || page.model.show_session_progress_in_sidebar() != before {
                cx.emit(SettingsEvent::ClientSettingsChanged);
            }
            cx.notify();
        });
        true
    }

    fn persist_client_settings(&mut self, cx: &mut Context<Self>) {
        if self.forward_client_edit(Self::persist_client_settings, cx) {
            return;
        }
        if !self.client_settings_writable {
            return;
        }
        let Some(path) = self.settings_path.clone() else {
            let error = "could not resolve the Client settings directory";
            self.model.set_error(error);
            Self::emit_toast(error, true, cx);
            cx.notify();
            return;
        };
        match self.save_queue.request(path) {
            SaveStart::Queued => {}
            SaveStart::Start { generation, path } => {
                self.start_client_save(generation, path, cx);
            }
        }
    }

    fn start_client_save(&mut self, generation: u64, path: PathBuf, cx: &mut Context<Self>) {
        let settings = self.model.client_settings().clone();
        let (tx, rx) = oneshot::channel();
        self.rt.spawn(async move {
            let result = tokio::task::spawn_blocking(move || settings.save_to_path(&path))
                .await
                .map_err(|err| format!("Client settings task failed: {err}"))
                .and_then(|result| result.map_err(|err| err.to_string()));
            drop(tx.send(result));
        });
        cx.spawn(async move |this, cx| {
            let result = match rx.await {
                Ok(result) => result,
                Err(_) => Err("Client settings task stopped unexpectedly".to_owned()),
            };
            drop(this.update(cx, |page, cx| {
                let (superseded, next) = match page.save_queue.finish(generation) {
                    SaveFinish::Stale => return,
                    SaveFinish::Idle { superseded } => (superseded, None),
                    SaveFinish::StartNext {
                        generation,
                        path,
                        superseded,
                    } => (superseded, Some((generation, path))),
                };
                if let Err(error) = result {
                    if superseded {
                        tracing::warn!(error, "superseded Client settings save failed");
                    } else {
                        tracing::warn!(error, "failed to save Client settings");
                        page.model.set_error(error.clone());
                        Self::emit_toast(format!("Client settings: {error}"), true, cx);
                    }
                }
                if let Some((generation, path)) = next {
                    page.start_client_save(generation, path, cx);
                } else {
                    cx.notify();
                }
            }));
        })
        .detach();
    }

    fn schedule_client_save(&mut self, cx: &mut Context<Self>) {
        if self.forward_client_edit(Self::schedule_client_save, cx) {
            return;
        }
        let generation = self.save_queue.next_debounce();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            drop(this.update(cx, |page, cx| {
                if page.save_queue.is_current_debounce(generation) {
                    page.persist_client_settings(cx);
                }
            }));
        })
        .detach();
    }

    fn choose_preset(&mut self, preset: EditorPreset, window: &mut Window, cx: &mut Context<Self>) {
        self.model.clear_status();
        self.model.set_editor_preset(preset);
        self.persist_client_settings(cx);
        if preset == EditorPreset::Custom {
            window.focus(self.focus.handle(SettingsField::CustomTemplate), cx);
        }
        cx.notify();
    }

    pub(crate) fn ui_scale(&self) -> UiScale {
        self.model.client_settings().ui_scale
    }

    pub(crate) fn set_ui_scale(&mut self, scale: UiScale, cx: &mut Context<Self>) {
        if self.ui_scale() == scale {
            return;
        }
        self.model.clear_status();
        let mut settings = self.model.client_settings().clone();
        settings.ui_scale = scale;
        self.model.set_client_settings(settings);
        self.persist_client_settings(cx);
        cx.emit(SettingsEvent::ClientSettingsChanged);
        cx.notify();
    }

    fn toggle_reduce_motion(&mut self, cx: &mut Context<Self>) {
        self.model.clear_status();
        let reduce = !self.model.reduce_motion();
        self.model.set_reduce_motion(reduce);
        cx.set_reduce_motion(reduce);
        self.persist_client_settings(cx);
        cx.notify();
    }

    fn toggle_show_session_progress_in_sidebar(&mut self, cx: &mut Context<Self>) {
        self.model.clear_status();
        let show = !self.model.show_session_progress_in_sidebar();
        self.set_show_session_progress_in_sidebar(show, cx);
        self.persist_client_settings(cx);
    }

    fn add_root(&mut self, cx: &mut Context<Self>) {
        self.model.clear_status();
        self.model.add_new_root();
        cx.notify();
    }

    fn remove_root(&mut self, index: usize, cx: &mut Context<Self>) {
        self.model.clear_status();
        self.model.remove_search_root(index);
        cx.notify();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        let (tx, rx) = oneshot::channel();
        self.rt.spawn(async move {
            let outcome = SettingsViewModel::fetch(client.as_ref()).await;
            drop(tx.send(outcome));
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                drop(this.update(cx, |page, cx| {
                    page.busy = false;
                    page.model
                        .set_error("Daemon settings task stopped unexpectedly");
                    Self::emit_toast("Daemon settings task stopped unexpectedly", true, cx);
                    cx.notify();
                }));
                return;
            };
            drop(this.update(cx, |page, cx| {
                page.busy = false;
                match result {
                    Ok(snapshot) => {
                        page.model.apply_snapshot(snapshot);
                        cx.emit(SettingsEvent::ClientSettingsChanged);
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to load Daemon settings");
                        page.model.set_error(err.to_string());
                        Self::emit_toast(err.to_string(), true, cx);
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn save_daemon(&mut self, cx: &mut Context<Self>) {
        if self.client.is_none() {
            self.model.set_error("Daemon is not connected");
            return;
        }
        if self.busy {
            return;
        }
        self.model.clear_status();
        if !self.model.daemon_fields_dirty() {
            self.model.set_notice("No changes to save");
            cx.notify();
            return;
        }
        self.send_update(self.model.daemon_update_params(), true, cx);
    }

    pub(crate) fn show_github_tickets(&self) -> bool {
        self.model.show_github_tickets.unwrap_or(true)
    }

    pub(crate) fn toggle_github_tickets(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.model.clear_status();
        self.send_update(
            zaino_protocol::SettingsUpdateParams {
                show_github_tickets: Some(!self.show_github_tickets()),
                ..Default::default()
            },
            false,
            cx,
        );
    }

    fn send_update(
        &mut self,
        params: zaino_protocol::SettingsUpdateParams,
        save_draft: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.model.clear_status();
        self.busy = true;
        let sent = self.model.draft();
        let (tx, rx) = oneshot::channel();
        self.rt.spawn(async move {
            let outcome = client.settings_update(params).await;
            drop(tx.send(outcome));
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                drop(this.update(cx, |page, cx| {
                    page.busy = false;
                    page.model
                        .set_error("settings.update task stopped unexpectedly");
                    Self::emit_toast("settings.update task stopped unexpectedly", true, cx);
                    cx.notify();
                }));
                return;
            };
            drop(this.update(cx, |page, cx| {
                page.busy = false;
                match result {
                    Ok(settings) => {
                        if save_draft {
                            page.model.apply_saved(&settings, &sent);
                        } else {
                            page.model.show_github_tickets = Some(settings.show_github_tickets);
                        }
                        cx.emit(SettingsEvent::ClientSettingsChanged);
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "settings.update failed");
                        page.model.set_error(err.to_string());
                        Self::emit_toast(err.to_string(), true, cx);
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn restart_daemon(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.model.set_error("Daemon is not connected");
            return;
        };
        if self.busy {
            return;
        }
        self.model.clear_status();
        self.busy = true;
        let (tx, rx) = oneshot::channel();
        self.rt.spawn(async move {
            let outcome = client.daemon_restart().await;
            drop(tx.send(outcome));
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                drop(this.update(cx, |page, cx| {
                    page.busy = false;
                    page.model
                        .set_error("daemon.restart task stopped unexpectedly");
                    Self::emit_toast("daemon.restart task stopped unexpectedly", true, cx);
                    cx.notify();
                }));
                return;
            };
            drop(this.update(cx, |page, cx| {
                page.busy = false;
                match result {
                    Ok(restart) => match page.model.apply_restart(&restart) {
                        Ok(()) => cx.emit(SettingsEvent::RestartAccepted),
                        Err(err) => {
                            tracing::warn!(error = %err, "daemon.restart was rejected");
                            Self::emit_toast(err.to_string(), true, cx);
                        }
                    },
                    Err(err) => {
                        tracing::warn!(error = %err, "daemon.restart failed");
                        page.model.set_error(err.to_string());
                        Self::emit_toast(err.to_string(), true, cx);
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    pub(crate) fn store_editor_disabled(&self) -> Option<&'static str> {
        let Some(store) = self.model.store_path() else {
            return Some("Store path unavailable");
        };
        self.editor().path(store).err()
    }

    pub fn open_store_in_editor(&mut self, cx: &mut Context<Self>) {
        self.model.clear_status();
        cx.notify();
        let Some(store) = self.model.store_path().map(str::to_owned) else {
            self.model.set_error("Store path is unavailable");
            return;
        };
        let editor = self.editor();
        let (tx, rx) = oneshot::channel();
        let store_for_task = store.clone();
        self.rt.spawn(async move {
            let result = editor
                .path(&store_for_task)
                .map_err(str::to_owned)
                .and_then(|path| editor.open(&path, None));
            drop(tx.send(result));
        });
        cx.spawn(async move |this, cx| {
            let result = match rx.await {
                Ok(result) => result,
                Err(_) => Err("editor launch task stopped unexpectedly".to_owned()),
            };
            drop(this.update(cx, |page, cx| {
                match result {
                    Ok(()) => Self::emit_toast(format!("Opened {store} in editor"), false, cx),
                    Err(error) => {
                        tracing::warn!(error, "failed to open Store in editor");
                        page.model.set_error(error.clone());
                        Self::emit_toast(error, true, cx);
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn emit_toast(text: impl Into<String>, is_error: bool, cx: &mut Context<Self>) {
        cx.emit(SettingsEvent::Toast {
            text: text.into(),
            is_error,
        });
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self.focus.focused(window) else {
            return;
        };
        match event.keystroke.key.as_str() {
            "escape" => {
                window.blur(cx);
                cx.stop_propagation();
                cx.notify();
            }
            "enter" => {
                if field == SettingsField::SearchRoot {
                    self.add_root(cx);
                } else if field == SettingsField::WorkspacePath {
                    self.add_workspace(cx);
                } else if matches!(
                    field,
                    SettingsField::CustomTemplate | SettingsField::RemoteTemplate
                ) {
                    self.persist_client_settings(cx);
                } else {
                    self.save_daemon(cx);
                }
                cx.stop_propagation();
                cx.notify();
            }
            _ => {}
        }
    }

    fn set_text(&mut self, field: SettingsField, text: String, cx: &mut Context<Self>) {
        self.model.clear_status();
        self.model.set_text(field, text);
        if field == SettingsField::WorkspacePath {
            self.workspace_confirm = None;
            self.workspace_add_busy = false;
            self.workspace_add_seq = self.workspace_add_seq.wrapping_add(1);
        } else if matches!(
            field,
            SettingsField::CustomTemplate | SettingsField::RemoteTemplate
        ) {
            self.schedule_client_save(cx);
        }
        cx.notify();
    }

    fn add_workspace(&mut self, cx: &mut Context<Self>) {
        self.model.clear_status();
        let path = self.model.workspace_path().trim().to_owned();
        if path.is_empty() {
            cx.notify();
            return;
        }
        self.send_workspace_add(path, None, cx);
    }

    fn confirm_workspace_add(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.workspace_confirm.clone() else {
            return;
        };
        if pending.daemon != self.daemon {
            self.workspace_confirm = None;
            cx.notify();
            return;
        }
        self.send_workspace_add(pending.path, Some(pending.common_dir), cx);
    }

    fn cancel_workspace_confirm(&mut self, cx: &mut Context<Self>) {
        self.model.clear_status();
        self.workspace_confirm = None;
        self.workspace_add_busy = false;
        self.workspace_add_seq = self.workspace_add_seq.wrapping_add(1);
        cx.notify();
    }

    /// Opens the hold-to-delete dialog for a managed worktree Workspace.
    pub(crate) fn request_archive(&mut self, workspace_id: &str, cx: &mut Context<Self>) {
        if self.archive_busy {
            return;
        }
        let Some(workspace) = self
            .model
            .workspaces()
            .iter()
            .find(|workspace| workspace.id == workspace_id && workspace.managed_worktree)
            .cloned()
        else {
            return;
        };
        let branch = workspace
            .branch
            .clone()
            .unwrap_or_else(|| "detached HEAD".to_owned());
        let flow = ArchiveFlow {
            workspace_id: workspace.id.clone(),
            path: workspace.path.clone(),
            name: workspace.name.clone(),
            branch: branch.clone(),
            force: false,
        };
        let request = HoldDeleteRequest {
            title: "Delete worktree".to_owned(),
            explanation: delete_explanation(&flow.name, &flow.branch),
            item_name: escape_terminal_text(&flow.name),
            branch: escape_terminal_text(&branch),
        };
        self.archive = Some(flow);
        self.archive_feedback = None;
        cx.emit(SettingsEvent::HoldDelete(request));
        cx.notify();
    }

    /// Forgets the pending archive after the developer closed the dialog.
    pub(crate) fn cancel_archive(&mut self, cx: &mut Context<Self>) {
        if !self.archive_busy && self.archive.take().is_some() {
            cx.notify();
        }
    }

    /// Starts the Daemon archive after a completed hold-to-delete action.
    pub(crate) fn archive_hold_completed(&mut self, cx: &mut Context<Self>) {
        if self.archive_busy {
            return;
        }
        let Some(flow) = self.archive.clone() else {
            return;
        };
        let Some(client) = self.client.clone() else {
            self.archive = None;
            self.archive_feedback = Some(ArchiveFeedback {
                workspace_id: flow.workspace_id.clone(),
                text: format!(
                    "Daemon is not connected. The worktree {} and its sessions stay on disk. The branch {} stays.",
                    escape_terminal_text(&flow.path),
                    escape_terminal_text(&flow.branch)
                ),
            });
            cx.emit(SettingsEvent::CloseHoldDelete);
            cx.emit(SettingsEvent::Toast {
                text: "Daemon is not connected".to_owned(),
                is_error: true,
            });
            cx.notify();
            return;
        };
        self.archive_busy = true;
        self.archive_seq = self.archive_seq.wrapping_add(1);
        let seq = self.archive_seq;
        let daemon = self.daemon.clone();
        let params = zaino_protocol::WorkspaceArchiveParams {
            workspace_id: flow.workspace_id.clone(),
            force: flow.force,
        };
        let target = client.clone();
        let task = self
            .rt
            .spawn(async move { target.workspace_archive(params).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            drop(this.update(cx, |page, cx| {
                if page.archive_seq != seq
                    || page.daemon != daemon
                    || !page
                        .client
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, &client))
                {
                    tracing::debug!(seq, "ignored stale workspace.archive response");
                    return;
                }
                page.archive_busy = false;
                match result {
                    Ok(Ok(())) => {
                        page.archive = None;
                        page.archive_feedback = None;
                        page.model.remove_workspace(&flow.workspace_id);
                        cx.emit(SettingsEvent::WorkspaceArchived {
                            workspace_id: flow.workspace_id,
                            name: flow.name,
                        });
                    }
                    Ok(Err(error)) => {
                        let message = daemon_error_message(&error);
                        if !flow.force && message.contains("confirmation required") {
                            if let Some(active) = page.archive.as_mut() {
                                active.force = true;
                            }
                            let request = HoldDeleteRequest {
                                title: "Delete worktree".to_owned(),
                                explanation: confirmation_explanation(&message, &flow.branch),
                                item_name: escape_terminal_text(&flow.name),
                                branch: escape_terminal_text(&flow.branch),
                            };
                            page.archive_feedback = Some(ArchiveFeedback {
                                workspace_id: flow.workspace_id,
                                text: archive_failure_text(&message, &flow.path, &flow.branch),
                            });
                            cx.emit(SettingsEvent::HoldDelete(request));
                        } else {
                            page.archive = None;
                            page.archive_feedback = Some(ArchiveFeedback {
                                workspace_id: flow.workspace_id,
                                text: archive_failure_text(&message, &flow.path, &flow.branch),
                            });
                            cx.emit(SettingsEvent::CloseHoldDelete);
                            cx.emit(SettingsEvent::Toast {
                                text: "Worktree archive failed".to_owned(),
                                is_error: true,
                            });
                        }
                    }
                    Err(error) => {
                        let message =
                            format!("Workspace archive task stopped unexpectedly: {error}");
                        page.archive = None;
                        page.archive_feedback = Some(ArchiveFeedback {
                            workspace_id: flow.workspace_id,
                            text: archive_failure_text(&message, &flow.path, &flow.branch),
                        });
                        cx.emit(SettingsEvent::CloseHoldDelete);
                        cx.emit(SettingsEvent::Toast {
                            text: "Worktree archive failed".to_owned(),
                            is_error: true,
                        });
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    /// Removes an archived Workspace after a `workspace.changed` notification.
    pub(crate) fn apply_workspace_archived(&mut self, workspace_id: &str, cx: &mut Context<Self>) {
        let removed = self.model.remove_workspace(workspace_id);
        if !self.archive_busy
            && self
                .archive
                .as_ref()
                .is_some_and(|flow| flow.workspace_id == workspace_id)
        {
            self.archive = None;
        }
        if removed {
            cx.notify();
        }
    }

    /// Refreshes the Workspace list after a `workspace.changed` notification.
    pub(crate) fn reload_workspaces(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let target = client.clone();
        let task = self.rt.spawn(async move { target.workspace_list().await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            drop(this.update(cx, |page, cx| {
                if !page
                    .client
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &client))
                {
                    return;
                }
                if let Ok(Ok(list)) = result
                    && page.model.workspaces() != list.workspaces.as_slice()
                {
                    page.model.set_workspaces(list.workspaces);
                    cx.notify();
                }
            }));
        })
        .detach();
    }

    pub(crate) fn archive_feedback(&self, workspace_id: &str) -> Option<&str> {
        self.archive_feedback
            .as_ref()
            .filter(|feedback| feedback.workspace_id == workspace_id)
            .map(|feedback| feedback.text.as_str())
    }

    /// Returns whether the Settings page awaits the confirmation hold.
    #[cfg(test)]
    pub(crate) fn archive_confirmation_pending(&self) -> bool {
        !self.archive_busy && self.archive.as_ref().is_some_and(|flow| flow.force)
    }

    /// Returns the exit code of the latest finished Workspace script.
    #[cfg(test)]
    pub(crate) fn script_finished_exit_code(&self) -> Option<i32> {
        self.script_runs
            .iter()
            .rev()
            .find_map(|run| run.finished.as_ref()?.exit_code)
    }

    /// Applies one `script.output` notification to the card of its operation.
    pub(crate) fn apply_script_output(
        &mut self,
        notification: zaino_protocol::ScriptOutputNotification,
        cx: &mut Context<Self>,
    ) {
        let index = self
            .script_runs
            .iter()
            .position(|run| run.operation_id == notification.operation_id)
            .unwrap_or_else(|| {
                self.script_runs.push(ScriptRunView {
                    operation_id: notification.operation_id.clone(),
                    workspace_id: notification.workspace_id.clone(),
                    script: notification.script,
                    output: String::new(),
                    finished: None,
                    cancel_requested: false,
                    cancel_error: None,
                    scroll: gpui::ScrollHandle::new(),
                });
                self.script_runs.len() - 1
            });
        let Some(view) = self.script_runs.get_mut(index) else {
            return;
        };
        view.workspace_id.clone_from(&notification.workspace_id);
        view.script = notification.script;
        match notification.event {
            zaino_protocol::ScriptOutputEvent::Started => {}
            zaino_protocol::ScriptOutputEvent::Stdout { text }
            | zaino_protocol::ScriptOutputEvent::Stderr { text } => {
                // Follow the end unless the developer scrolled up.
                let at_end = view.scroll.offset().y <= gpui::px(1.0) - view.scroll.max_offset().y;
                append_script_output(&mut view.output, &text);
                if at_end {
                    view.scroll.scroll_to_bottom();
                }
            }
            zaino_protocol::ScriptOutputEvent::Finished { exit_code, error } => {
                view.finished = Some(ScriptFinished { exit_code, error });
                view.cancel_requested = false;
                self.drop_old_script_runs();
            }
        }
        cx.notify();
    }

    fn drop_old_script_runs(&mut self) {
        let finished = self
            .script_runs
            .iter()
            .filter(|run| run.finished.is_some())
            .count();
        let mut excess = finished.saturating_sub(FINISHED_SCRIPT_RUNS);
        self.script_runs.retain(|run| {
            let drop_run = excess > 0 && run.finished.is_some();
            if drop_run {
                excess -= 1;
            }
            !drop_run
        });
    }

    fn script_run_mut(&mut self, operation_id: &str) -> Option<&mut ScriptRunView> {
        self.script_runs
            .iter_mut()
            .find(|run| run.operation_id == operation_id)
    }

    /// Requests cancellation of one Workspace script operation.
    pub(crate) fn cancel_script(&mut self, operation_id: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(run) = self.script_run_mut(operation_id) else {
            return;
        };
        if run.finished.is_some() || run.cancel_requested {
            return;
        }
        run.cancel_requested = true;
        run.cancel_error = None;
        let operation_id = run.operation_id.clone();
        let target = client.clone();
        let params = zaino_protocol::WorkspaceOperation {
            operation_id: operation_id.clone(),
        };
        let task = self
            .rt
            .spawn(async move { target.workspace_cancel_operation(params).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            drop(this.update(cx, |page, cx| {
                if !page
                    .client
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &client))
                {
                    return;
                }
                if let Some(run) = page.script_run_mut(&operation_id) {
                    match result {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            run.cancel_requested = false;
                            run.cancel_error = Some(daemon_error_message(&error));
                        }
                        Err(error) => {
                            run.cancel_requested = false;
                            run.cancel_error =
                                Some(format!("Workspace cancel task stopped: {error}"));
                        }
                    }
                    cx.notify();
                }
            }));
        })
        .detach();
    }

    fn send_workspace_add(
        &mut self,
        path: String,
        confirmed_common_dir: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            self.model.set_error("Daemon is not connected");
            cx.notify();
            return;
        };
        if self.workspace_add_busy {
            return;
        }
        self.workspace_add_busy = true;
        if confirmed_common_dir.is_none() {
            self.workspace_confirm = None;
        }
        self.workspace_add_seq = self.workspace_add_seq.wrapping_add(1);
        let seq = self.workspace_add_seq;
        let daemon = self.daemon.clone();
        self.model.clear_status();
        cx.notify();

        let target = client.clone();
        let params = zaino_protocol::WorkspaceAddParams {
            path,
            confirmed_common_dir,
        };
        let (tx, rx) = oneshot::channel();
        self.rt.spawn(async move {
            let outcome = target.workspace_add(params).await;
            drop(tx.send(outcome));
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                drop(this.update(cx, |page, cx| {
                    if page.workspace_add_seq == seq && page.daemon == daemon {
                        page.workspace_add_busy = false;
                        page.model
                            .set_error("Workspace add task stopped unexpectedly");
                        cx.notify();
                    }
                }));
                return;
            };
            drop(this.update(cx, |page, cx| {
                if !page
                    .client
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &client))
                    || page.daemon != daemon
                    || page.workspace_add_seq != seq
                {
                    tracing::debug!(seq, "ignored stale workspace.add response");
                    return;
                }
                page.workspace_add_busy = false;
                match result {
                    Ok(added) => {
                        page.workspace_confirm = None;
                        page.model.clear_workspace_path();
                        let name = added.workspace.name.clone();
                        page.model.upsert_workspace(added.workspace);
                        page.model.set_notice(format!("Added workspace {name}"));
                        Self::emit_toast(format!("Added workspace {name}"), false, cx);
                    }
                    Err(err) => {
                        if let Some(pending) = workspace_add_confirmation(&daemon, &err) {
                            page.workspace_confirm = Some(pending);
                        } else {
                            page.workspace_confirm = None;
                            page.model.set_error(err.to_string());
                            Self::emit_toast(err.to_string(), true, cx);
                        }
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }
}

fn append_script_output(output: &mut String, text: &str) {
    const LIMIT: usize = 64 * 1024;
    if text.len() >= LIMIT {
        let start = text.len() - LIMIT;
        let start = text.floor_char_boundary(start);
        output.clear();
        output.push_str(&text[start..]);
        return;
    }
    output.push_str(text);
    if output.len() > LIMIT {
        let mut start = output.len() - LIMIT;
        while !output.is_char_boundary(start) {
            start += 1;
        }
        output.drain(..start);
    }
}

fn delete_explanation(name: &str, branch: &str) -> String {
    let (name, branch) = (escape_terminal_text(name), escape_terminal_text(branch));
    format!(
        "This removes {name} and archives its sessions. Ignored files in the worktree are deleted too. It can’t be undone. The branch {branch} stays."
    )
}

fn confirmation_explanation(message: &str, branch: &str) -> String {
    let branch = escape_terminal_text(branch);
    let submodules = message.contains("submodule");
    let uncommitted = message.contains("uncommitted changes");
    // This message also names uncommitted changes, so test for it first.
    if message.contains("Git data is missing") {
        return format!(
            "The Git data of this worktree is missing. Zaino cannot check for uncommitted changes. Holding deletes all files in the folder. It can’t be undone. The branch {branch} stays."
        );
    }
    let reason = match (submodules, uncommitted) {
        (true, true) => "This worktree contains submodules and has uncommitted changes. Holding discards those changes and deletes it and its submodules.".to_owned(),
        (true, false) => "This worktree contains submodules. Holding deletes it and its submodules, with any uncommitted changes inside them.".to_owned(),
        (false, true) => "This worktree has uncommitted changes. Holding discards those changes.".to_owned(),
        (false, false) => format!(
            "The Daemon asked for confirmation: {}.",
            escape_terminal_text(message)
        ),
    };
    format!(
        "{reason} Ignored files are deleted too. It can’t be undone. The branch {branch} stays."
    )
}

fn archive_failure_text(message: &str, path: &str, branch: &str) -> String {
    let (path, branch) = (escape_terminal_text(path), escape_terminal_text(branch));
    let shown = escape_terminal_text(message);
    if message.starts_with("Sessions archived, worktree archive incomplete") {
        format!(
            "Sessions are archived and keep their history. The worktree archive is incomplete for {path}: {shown}. The branch {branch} stays. Use Delete… again to retry cleanup."
        )
    } else if message.contains("archive cancelled") {
        format!(
            "Archive cancelled. The worktree {path} and its sessions stay on disk. The branch {branch} stays."
        )
    } else if message.contains("confirmation required") {
        format!(
            "Archive refused: {shown}. The worktree {path} and its sessions stay on disk. The branch {branch} stays."
        )
    } else {
        format!(
            "Archive failed: {shown}. The Client removed no files. Check {path}; the branch {branch} stays."
        )
    }
}

fn daemon_error_message(error: &DaemonClientError) -> String {
    match error {
        DaemonClientError::Rpc { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

fn workspace_add_confirmation(
    daemon: &DaemonId,
    err: &DaemonClientError,
) -> Option<PendingWorkspaceConfirm> {
    let DaemonClientError::Rpc {
        data: Some(data), ..
    } = err
    else {
        return None;
    };
    let parsed =
        serde_json::from_value::<zaino_protocol::WorkspaceAddErrorData>(data.clone()).ok()?;
    match parsed {
        zaino_protocol::WorkspaceAddErrorData::ConfirmCommonDir {
            common_dir,
            git_dir,
            path,
            reason,
            matches_workspace,
        } => Some(PendingWorkspaceConfirm {
            daemon: daemon.clone(),
            path,
            common_dir,
            git_dir,
            reason,
            matches_workspace,
        }),
    }
}

#[cfg(test)]
mod tests {
    use crate::ui::test_frames::DrawnBounds as _;
    use gpui::TestBackgroundExecutorExt as _;
    use std::time::{Duration, Instant};

    use gpui::{AppContext as _, TestAppContext};
    use tempfile::TempDir;

    use super::*;
    use crate::model::settings::CLIENT_SETTINGS_FILE;
    use crate::test_support;

    fn approval_poll_counts(app: &mut TestAppContext, hide: bool) -> (usize, usize) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
        );
        let (page, mut view) = app.add_window_view(|_, cx| SettingsPage::new(rt.clone(), None, cx));
        let view = &mut view;
        page.update(view, |page, cx| {
            page.client = Some(Arc::new(crate::daemon_client::MockDaemonClient::new()));
            cx.notify();
        });
        view.run_until_parked_with_frame();
        view.background_executor()
            .advance_clock(Duration::from_secs(5));
        view.run_until_parked_with_frame();
        page.update(view, |page, cx| {
            assert_eq!(page.approval_refresh.requests, 0, "closed review");
            page.scripts = Some(Vec::new());
            cx.notify();
        });
        view.run_until_parked_with_frame();
        if hide {
            view.update(|window, cx| {
                window.replace_root(cx, |_, _| gpui::Empty);
            });
            view.run_until_parked_with_frame();
        }
        let before = page.read_with(view, |page, _| page.approval_refresh.renders);
        for _ in 0..3 {
            view.background_executor()
                .advance_clock(Duration::from_secs(5));
            view.run_until_parked_with_frame();
            rt.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
            view.run_until_parked_with_frame();
        }
        page.read_with(view, |page, _| {
            assert!(!page.approval_refresh.busy);
            (
                page.approval_refresh.requests,
                page.approval_refresh.renders - before,
            )
        })
    }

    #[gpui::test]
    fn unchanged_approval_polls_do_not_render(app: &mut TestAppContext) {
        assert_eq!(approval_poll_counts(app, false), (3, 0));
    }

    #[gpui::test]
    fn hidden_settings_stop_approval_polls(app: &mut TestAppContext) {
        assert_eq!(approval_poll_counts(app, true), (0, 0));
    }

    #[gpui::test]
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn local_motion_change_preserves_remote_editor(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap(),
        );
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join(CLIENT_SETTINGS_FILE);
        let local =
            app.update(|cx| cx.new(|cx| SettingsPage::new(rt.clone(), Some(path.clone()), cx)));
        let wait = |app: &mut TestAppContext, ready: &dyn Fn(&mut TestAppContext) -> bool| {
            let deadline = test_support::deadline();
            while !ready(app) {
                assert!(Instant::now() < deadline);
                rt.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
                app.run_until_parked_with_frame();
            }
        };
        wait(app, &|app| {
            app.update(|cx| local.read(cx).client_settings_writable)
        });
        let remote = app.update(|cx| {
            cx.new(|cx| SettingsPage::for_remote(&local, DaemonId(Some("remote".into())), cx))
        });
        wait(app, &|app| {
            app.update(|cx| remote.read(cx).client_settings_writable)
        });
        app.update(|cx| {
            remote.update(cx, |page, cx| {
                page.model.set_editor_preset(EditorPreset::Zed);
                page.persist_client_settings(cx);
            });
        });
        wait(app, &|_| {
            ClientSettings::load_from_path(&path)
                .is_ok_and(|s| s.editor_preset == EditorPreset::Zed)
        });
        app.update(|cx| local.update(cx, SettingsPage::toggle_reduce_motion));
        assert!(app.update(|cx| remote.read(cx).reduce_motion()));
        wait(app, &|_| {
            ClientSettings::load_from_path(&path).is_ok_and(|s| s.reduce_motion)
        });
        assert_eq!(
            ClientSettings::load_from_path(&path).unwrap().editor_preset,
            EditorPreset::Zed
        );
    }

    #[gpui::test]
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn sidebar_progress_switch_persists_with_other_client_settings(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap(),
        );
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join(CLIENT_SETTINGS_FILE);
        let page =
            app.update(|cx| cx.new(|cx| SettingsPage::new(rt.clone(), Some(path.clone()), cx)));
        let wait = |app: &mut TestAppContext, ready: &dyn Fn(&mut TestAppContext) -> bool| {
            let deadline = test_support::deadline();
            while !ready(app) {
                assert!(Instant::now() < deadline);
                rt.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
                app.run_until_parked_with_frame();
            }
        };
        wait(app, &|app| {
            app.update(|cx| page.read(cx).client_settings_writable)
        });
        app.update(|cx| assert!(page.read(cx).show_session_progress_in_sidebar()));
        app.update(|cx| {
            page.update(cx, SettingsPage::toggle_show_session_progress_in_sidebar);
        });
        wait(app, &|_| {
            ClientSettings::load_from_path(&path).is_ok_and(|settings| {
                !settings.show_session_progress_in_sidebar && !settings.reduce_motion
            })
        });
        app.update(|cx| {
            page.update(cx, SettingsPage::toggle_show_session_progress_in_sidebar);
        });
        wait(app, &|_| {
            ClientSettings::load_from_path(&path)
                .is_ok_and(|settings| settings.show_session_progress_in_sidebar)
        });
    }

    #[gpui::test]
    async fn remote_rtk_actions_use_the_remote_daemon(app: &mut TestAppContext) {
        use crate::daemon_client::MockDaemonClient;

        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap(),
        );
        let local = Arc::new(MockDaemonClient::new());
        let remote = Arc::new(MockDaemonClient::new());
        let local_page = app.new(|cx| SettingsPage::new(rt.clone(), None, cx));
        local_page.update(app, |page, cx| page.connect(local.clone(), cx));
        let remote_page = app
            .new(|cx| SettingsPage::for_remote(&local_page, DaemonId(Some("remote".into())), cx));
        remote_page.update(app, |page, cx| page.connect(remote.clone(), cx));
        let drain = |app: &mut TestAppContext| {
            rt.block_on(tokio::task::yield_now());
            app.run_until_parked_with_frame();
        };
        drain(app);
        remote_page.update(app, SettingsPage::request_rtk_install);
        remote_page.update(app, SettingsPage::confirm_rtk_install);
        drain(app);
        for action in [RtkAction::Wire, RtkAction::Status] {
            remote_page.update(app, |page, cx| page.run_rtk(action, cx));
            drain(app);
        }
        app.update(|cx| {
            assert!(matches!(&remote_page.read(cx).rtk, RtkView::Ready(status)
                if status.version.is_some() && status.wired));
        });
        let unchanged = local.rtk(RtkAction::Status).await.unwrap();
        assert!(unchanged.version.is_none() && !unchanged.wired);
    }

    #[gpui::test]
    fn completed_status_cannot_replace_pending_install(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("runtime"),
        );
        let page = app.new(|cx| {
            let mut page = SettingsPage::new(rt.clone(), None, cx);
            page.client = Some(Arc::new(crate::daemon_client::MockDaemonClient::new()));
            page.run_rtk(RtkAction::Status, cx);
            page
        });
        rt.block_on(tokio::task::yield_now());
        page.update(app, |page, cx| {
            assert!(
                page.rtk_status
                    .as_ref()
                    .is_some_and(tokio::task::AbortHandle::is_finished)
            );
            page.request_rtk_install(cx);
            page.confirm_rtk_install(cx);
        });
        app.run_until_parked_with_frame();
        app.update(|cx| {
            assert!(matches!(
                page.read(cx).rtk,
                RtkView::Pending("Installing RTK…")
            ));
        });
    }

    #[gpui::test]
    async fn rtk_install_requires_confirmation(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("runtime"),
        );
        let mock = Arc::new(crate::daemon_client::MockDaemonClient::new());
        let missing = mock.rtk(RtkAction::Status).await.expect("status");
        let page = app.new(|cx| {
            let mut page = SettingsPage::new(rt.clone(), None, cx);
            page.client = Some(mock.clone());
            page.rtk = RtkView::Ready(missing);
            page
        });

        let installs = || mock.install_calls.load(std::sync::atomic::Ordering::SeqCst);
        page.update(app, SettingsPage::confirm_rtk_install);
        rt.block_on(tokio::task::yield_now());
        app.run_until_parked_with_frame();
        assert_eq!(installs(), 0);

        page.update(app, SettingsPage::request_rtk_install);
        rt.block_on(tokio::task::yield_now());
        app.run_until_parked_with_frame();
        app.update(|cx| assert!(matches!(page.read(cx).rtk, RtkView::Confirm)));
        assert_eq!(installs(), 0);

        page.update(app, SettingsPage::confirm_rtk_install);
        rt.block_on(tokio::task::yield_now());
        app.run_until_parked_with_frame();
        assert_eq!(installs(), 1);
    }

    #[gpui::test]
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    async fn settings_save_completion_starts_the_queued_write(app: &mut TestAppContext) {
        tokio::task::yield_now().await;
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("runtime"),
        );
        let tmp = TempDir::new().expect("temp dir");
        let path = tmp.path().join(CLIENT_SETTINGS_FILE);
        let page = app.update(|cx| {
            cx.new(|cx| SettingsPage {
                local: None,
                host_paths: None,
                connections: None,
                progress_subscriptions: Vec::new(),
                rt: rt.clone(),
                model: SettingsViewModel::new(ClientSettings::default()),
                focus: SettingsFocus::new(cx),
                client: None,
                settings_path: Some(path.clone()),
                client_settings_writable: true,
                busy: false,
                daemon: DaemonId::default(),
                workspace_add_seq: 0,
                workspace_add_busy: false,
                workspace_confirm: None,
                archive: None,
                archive_busy: false,
                archive_seq: 0,
                archive_feedback: None,
                script_runs: Vec::new(),
                rtk: RtkView::Pending("Disconnected"),
                approval_refresh: ApprovalRefresh::default(),
                scripts: None,
                rtk_status: None,
                save_queue: ClientSaveQueue::default(),
            })
        });

        app.update(|cx| {
            page.update(cx, |page, cx| {
                page.model.set_editor_preset(EditorPreset::Custom);
                page.model
                    .set_text(SettingsField::CustomTemplate, "first".to_owned());
                page.persist_client_settings(cx);
            });
        });

        // The second request is queued while the first write is in flight. Only
        // the real save completion callback can start it.
        app.update(|cx| {
            page.update(cx, |page, cx| {
                page.model
                    .set_text(SettingsField::CustomTemplate, "first-queued".to_owned());
                page.persist_client_settings(cx);
            });
        });

        let deadline = test_support::deadline();
        loop {
            rt.block_on(async {
                tokio::time::sleep(Duration::from_millis(2)).await;
            });
            app.run_until_parked_with_frame();
            if ClientSettings::load_from_path(&path)
                .is_ok_and(|settings| settings.custom_local_template == "first-queued")
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the queued Client settings write never ran"
            );
        }
    }

    use gpui::{ClipboardItem, Entity, VisualTestContext};

    fn focused_machine_field(
        cx: &mut TestAppContext,
        value: &str,
    ) -> (Entity<SettingsPage>, VisualTestContext) {
        let rt = Arc::new(Runtime::new().expect("runtime"));
        cx.add_window_view(|window, cx| {
            let focus = SettingsFocus::new(cx);
            window.focus(focus.handle(SettingsField::Machine), cx);
            let mut model = SettingsViewModel::new(ClientSettings::default());
            model.set_machine(value);
            SettingsPage {
                local: None,
                host_paths: None,
                connections: None,
                progress_subscriptions: Vec::new(),
                rt,
                model,
                focus,
                client: None,
                settings_path: None,
                client_settings_writable: false,
                busy: false,
                daemon: DaemonId::default(),
                workspace_add_seq: 0,
                workspace_add_busy: false,
                workspace_confirm: None,
                archive: None,
                archive_busy: false,
                archive_seq: 0,
                archive_feedback: None,
                script_runs: Vec::new(),
                rtk: RtkView::Pending("Disconnected"),
                approval_refresh: ApprovalRefresh::default(),
                scripts: None,
                rtk_status: None,
                save_queue: ClientSaveQueue::default(),
            }
        })
    }

    #[gpui::test]
    fn typing_follows_caret_movement(cx: &mut TestAppContext) {
        let (page, mut cx) = focused_machine_field(cx, "abcd");

        cx.simulate_keystrokes("left");
        cx.simulate_input("x");
        cx.simulate_keystrokes("home right");
        cx.simulate_input("y");
        cx.simulate_keystrokes("end");
        cx.simulate_input("z");
        page.read_with(&cx, |page, _| assert_eq!(page.model.machine(), "aybcxdz"));
    }

    #[gpui::test]
    fn editing_preserves_line_breaks_in_a_loaded_value(cx: &mut TestAppContext) {
        let (page, mut cx) = focused_machine_field(cx, "a\r\nb");
        cx.simulate_keystrokes("left");
        cx.simulate_input("x");
        page.read_with(&cx, |page, _| assert_eq!(page.model.machine(), "a\r\nxb"));
    }

    #[gpui::test]
    fn delete_removes_the_character_after_the_caret(cx: &mut TestAppContext) {
        let (page, mut cx) = focused_machine_field(cx, "ae\u{301}b");
        cx.simulate_keystrokes("home right delete");
        page.read_with(&cx, |page, _| assert_eq!(page.model.machine(), "ab"));
    }

    #[gpui::test]
    fn shift_arrows_extend_and_shrink_the_selection(cx: &mut TestAppContext) {
        let (page, mut cx) = focused_machine_field(cx, "abcd");
        cx.simulate_keystrokes("left shift-left shift-left shift-right");
        cx.simulate_input("x");
        page.read_with(&cx, |page, _| assert_eq!(page.model.machine(), "abxd"));
    }

    #[gpui::test]
    fn select_all_paste_and_backspace_edit_the_field(cx: &mut TestAppContext) {
        let (page, mut cx) = focused_machine_field(cx, "abcd");
        cx.update(|_, cx| {
            cx.write_clipboard(
                gpui::ClipboardKind::Standard,
                ClipboardItem::new_string("a\nb".to_owned()),
            );
        });
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-a cmd-v backspace"
        } else {
            "ctrl-a ctrl-v backspace"
        });
        page.read_with(&cx, |page, _| assert_eq!(page.model.machine(), "a"));
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn dragging_past_the_field_edge_keeps_the_selection(cx: &mut TestAppContext) {
        use gpui::{Modifiers, MouseButton, point, px};

        let (page, mut cx) = focused_machine_field(cx, "abcd");
        let bounds = cx
            .drawn_bounds("settings-machine")
            .expect("machine field bounds");
        let start = point(bounds.right() - px(3.0), bounds.center().y);
        let end = point(bounds.left() - px(5.0), bounds.center().y);
        let modifiers = Modifiers::default();
        cx.simulate_mouse_down(start, MouseButton::Left, modifiers);
        cx.simulate_mouse_move(end, MouseButton::Left, modifiers);
        cx.simulate_mouse_up(end, MouseButton::Left, modifiers);
        cx.simulate_input("x");
        page.read_with(&cx, |page, _| assert_eq!(page.model.machine(), "x"));
    }

    #[gpui::test]
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn workspace_add_confirmation_card_cancel_and_confirm_send_exact_common_dir(
        app: &mut TestAppContext,
    ) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
        client.require_workspace_confirmation(
            "/tmp/wt-unseen",
            "/tmp/repo-b/.git",
            "/tmp/repo-b/.git/worktrees/wt-unseen",
        );

        let (page, mut view) = app.add_window_view(|_, cx| {
            let mut page = SettingsPage::new(rt.clone(), None, cx);
            page.connect(client.clone(), cx);
            page
        });
        let view = &mut view;

        page.update(view, |page, cx| {
            page.set_text(
                SettingsField::WorkspacePath,
                "/tmp/wt-unseen".to_owned(),
                cx,
            );
            page.add_workspace(cx);
        });

        let deadline = test_support::deadline();
        loop {
            rt.block_on(tokio::task::yield_now());
            view.run_until_parked_with_frame();
            if page.read_with(view, |page, _| page.workspace_confirm.is_some()) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "confirmation card did not appear"
            );
        }

        page.read_with(view, |page, _| {
            let confirm = page.workspace_confirm.as_ref().expect("confirmation");
            assert_eq!(confirm.path, "/tmp/wt-unseen");
            assert_eq!(confirm.common_dir, "/tmp/repo-b/.git");
        });

        // Cancel clears the card and registers nothing.
        page.update(view, SettingsPage::cancel_workspace_confirm);
        view.run_until_parked_with_frame();
        page.read_with(view, |page, _| assert!(page.workspace_confirm.is_none()));
        assert_eq!(client.workspace_add_calls().len(), 1);
        assert_eq!(
            rt.block_on(client.workspace_list())
                .expect("list")
                .workspaces
                .len(),
            0
        );

        // Retry and click Add: sends the exact shown common dir.
        page.update(view, SettingsPage::add_workspace);
        let deadline = test_support::deadline();
        loop {
            rt.block_on(tokio::task::yield_now());
            view.run_until_parked_with_frame();
            if page.read_with(view, |page, _| page.workspace_confirm.is_some()) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "confirmation card did not reopen"
            );
        }

        page.update(view, SettingsPage::confirm_workspace_add);
        let deadline = test_support::deadline();
        loop {
            rt.block_on(tokio::task::yield_now());
            view.run_until_parked_with_frame();
            if page.read_with(view, |page, _| {
                page.workspace_confirm.is_none() && !page.workspace_add_busy
            }) {
                break;
            }
            assert!(Instant::now() < deadline, "confirmed add did not finish");
        }

        let calls = client.workspace_add_calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[2].path, "/tmp/wt-unseen");
        assert_eq!(
            calls[2].confirmed_common_dir.as_deref(),
            Some("/tmp/repo-b/.git")
        );
        assert_eq!(
            rt.block_on(client.workspace_list())
                .expect("list")
                .workspaces
                .len(),
            1
        );
    }

    #[gpui::test]
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn workspace_add_shows_changed_pin_error_without_confirmation(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
        let response = client.hold_workspace_add();
        let (page, mut view) = app.add_window_view(|_, cx| {
            let mut page = SettingsPage::new(rt.clone(), None, cx);
            page.connect(client.clone(), cx);
            page
        });
        let view = &mut view;
        let loaded = test_support::deadline();
        while page.read_with(view, |page, _| page.busy) {
            rt.block_on(tokio::task::yield_now());
            view.run_until_parked_with_frame();
            assert!(Instant::now() < loaded, "Settings load timed out");
        }
        page.update(view, |page, cx| {
            page.set_text(SettingsField::WorkspacePath, "/repo".to_owned(), cx);
            page.add_workspace(cx);
        });
        let message = "The Git common directory for this Workspace has changed since registration.";
        assert!(
            response
                .send(Err(DaemonClientError::Rpc {
                    code: zaino_protocol::DOMAIN_ERROR,
                    message: message.to_owned(),
                    data: None,
                }))
                .is_ok()
        );
        let deadline = test_support::deadline();
        while page.read_with(view, |page, _| page.workspace_add_busy) {
            rt.block_on(tokio::task::yield_now());
            view.run_until_parked_with_frame();
            assert!(Instant::now() < deadline, "Workspace add timed out");
        }
        page.read_with(view, |page, _| {
            assert!(
                page.model
                    .error()
                    .is_some_and(|error| error.contains(message))
            );
            assert!(page.model.notice().is_none());
            assert!(page.workspace_confirm.is_none());
            assert_eq!(page.model.workspace_path(), "/repo");
        });
    }

    #[gpui::test]
    fn workspace_add_ignores_stale_response_for_other_daemon_or_path(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let client_one = Arc::new(crate::daemon_client::MockDaemonClient::new());
        let client_two = Arc::new(crate::daemon_client::MockDaemonClient::new());
        let held_path = client_one.hold_workspace_add();
        let held_daemon = client_one.hold_workspace_add();

        let (page, mut view) = app.add_window_view(|_, cx| {
            let mut page = SettingsPage::new(rt.clone(), None, cx);
            page.connect(client_one.clone(), cx);
            page
        });
        let view = &mut view;

        let stale_err = || DaemonClientError::Rpc {
            code: zaino_protocol::DOMAIN_ERROR,
            message: "confirm".to_owned(),
            data: serde_json::to_value(zaino_protocol::WorkspaceAddErrorData::ConfirmCommonDir {
                common_dir: "/tmp/repo-old/.git".to_owned(),
                git_dir: "/tmp/repo-old/.git/worktrees/wt-old".to_owned(),
                path: "/tmp/wt-old".to_owned(),
                reason: "confirm".to_owned(),
                matches_workspace: None,
            })
            .ok(),
        };

        // 1. Editing the path while a request is in flight invalidates the stale response.
        page.update(view, |page, cx| {
            page.set_text(SettingsField::WorkspacePath, "/tmp/wt-old".to_owned(), cx);
            page.add_workspace(cx);
        });
        page.update(view, |page, cx| {
            page.set_text(SettingsField::WorkspacePath, "/tmp/wt-new".to_owned(), cx);
        });
        drop(held_path.send(Err(stale_err())));
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        page.read_with(view, |page, _| assert!(page.workspace_confirm.is_none()));

        // 2. Switching Daemon/client while a request is in flight invalidates the stale response.
        page.update(view, SettingsPage::add_workspace);
        page.update(view, |page, cx| {
            page.daemon = DaemonId(Some("other-daemon".to_owned()));
            page.connect(client_two.clone(), cx);
        });
        drop(held_daemon.send(Err(stale_err())));
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        page.read_with(view, |page, _| assert!(page.workspace_confirm.is_none()));
    }

    #[gpui::test]
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn workspace_add_confirmation_card_shows_matching_workspace_and_escapes_controls(
        app: &mut TestAppContext,
    ) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
        let crafted_path = "/tmp/wt-\u{202e}evil\nline";
        let crafted_common = "/tmp/repo-\u{202e}b\n/.git";
        client.require_workspace_confirmation_with_match(
            crafted_path,
            crafted_common,
            "/tmp/repo-b/.git/worktrees/wt",
            zaino_protocol::MatchingWorkspaceRef {
                id: "ws-1".to_owned(),
                path: "/tmp/repo-\u{202e}b\n".to_owned(),
            },
        );

        let (page, mut view) = app.add_window_view(|_, cx| {
            let mut page = SettingsPage::new(rt.clone(), None, cx);
            page.connect(client.clone(), cx);
            page
        });
        let view = &mut view;

        page.update(view, |page, cx| {
            page.set_text(SettingsField::WorkspacePath, crafted_path.to_owned(), cx);
            page.add_workspace(cx);
        });

        let deadline = test_support::deadline();
        loop {
            rt.block_on(tokio::task::yield_now());
            view.run_until_parked_with_frame();
            if page.read_with(view, |page, _| page.workspace_confirm.is_some()) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "confirmation card did not appear"
            );
        }

        page.read_with(view, |page, _| {
            let confirm = page.workspace_confirm.as_ref().expect("confirmation");
            let lines = workspace_confirm_display_lines(confirm);
            assert_eq!(
                lines.matches_workspace.as_deref(),
                Some("Belongs to Workspace repo-\\u{202e}b\\n (/tmp/repo-\\u{202e}b\\n)")
            );
            assert_eq!(lines.path, "Path: /tmp/wt-\\u{202e}evil\\nline");
            assert_eq!(lines.common_dir, "Common dir: /tmp/repo-\\u{202e}b\\n/.git");
        });
    }

    #[gpui::test]
    fn render_scripts_escapes_cyrillic_lookalike_store_path_and_preserves_ascii(
        app: &mut TestAppContext,
    ) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let (page, mut view) = app.add_window_view(|_, cx| SettingsPage::new(rt.clone(), None, cx));
        let view = &mut view;

        let ascii_path = "/tmp/repo/zaino";
        let cyrillic_user_path = "/home/\u{0418}\u{0432}\u{0430}\u{043d}/repo";
        let cyrillic_path = "/tmp/r\u{0435}po/zain\u{043e}";

        page.update(view, |page, cx| {
            page.scripts = Some(vec![
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-ascii".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: ascii_path.to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: "cargo test".to_owned(),
                },
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-cyrillic-user".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: cyrillic_user_path.to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: "cargo test".to_owned(),
                },
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-cyrillic".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: cyrillic_path.to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: "cargo test".to_owned(),
                },
            ]);
            cx.notify();
        });
        view.run_until_parked_with_frame();

        assert!(
            view.drawn_bounds("settings-script-path-/tmp/repo/zaino")
                .is_some(),
            "ASCII store_path should render unchanged"
        );
        assert!(
            view.drawn_bounds("settings-script-path-/home/\u{0418}\u{0432}\u{0430}\u{043d}/repo")
                .is_some(),
            "fully Cyrillic segment store_path should render unchanged"
        );
        assert!(
            view.drawn_bounds("settings-script-path-/tmp/r\\u{435}po/zain\\u{43e}")
                .is_some(),
            "mixed-script Cyrillic-lookalike store_path should render escaped"
        );
    }

    #[gpui::test]
    fn render_scripts_warns_when_command_names_checkout_path(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let (page, mut view) = app.add_window_view(|_, cx| SettingsPage::new(rt.clone(), None, cx));
        let view = &mut view;

        page.update(view, |page, cx| {
            page.scripts = Some(vec![
                // Must trigger: names a relative path inside the checkout.
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-path".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: "/tmp/repo".to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: "./scripts/check.sh".to_owned(),
                },
                // Nearest command that must not trigger: bare tool + subcommand with no path separator.
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-bare".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: "/tmp/repo".to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: "cargo test".to_owned(),
                },
            ]);
            cx.notify();
        });
        view.run_until_parked_with_frame();

        assert!(
            view.drawn_bounds("settings-script-path-warning-0")
                .is_some(),
            "relative checkout path command should show a warning"
        );
        assert!(
            view.drawn_bounds("settings-script-path-warning-1")
                .is_none(),
            "nearest non-path command (`cargo test`) should not show a warning"
        );
    }

    #[gpui::test]
    fn render_scripts_warns_when_interpreter_runs_checkout_script(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let (page, mut view) = app.add_window_view(|_, cx| SettingsPage::new(rt.clone(), None, cx));
        let view = &mut view;

        page.update(view, |page, cx| {
            page.scripts = Some(vec![
                // Must trigger: an interpreter runs a checkout-relative script without a separator.
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-bash".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: "/tmp/repo".to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: "bash check.sh".to_owned(),
                },
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-python".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: "/tmp/repo".to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: "python check.py".to_owned(),
                },
                // Nearest non-script subcommand: must not trigger.
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-cargo".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: "/tmp/repo".to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: "cargo test".to_owned(),
                },
            ]);
            cx.notify();
        });
        view.run_until_parked_with_frame();

        assert!(
            view.drawn_bounds("settings-script-path-warning-0")
                .is_some(),
            "`bash check.sh` runs a checkout-relative script and should show a warning"
        );
        assert!(
            view.drawn_bounds("settings-script-path-warning-1")
                .is_some(),
            "`python check.py` runs a checkout-relative script and should show a warning"
        );
        assert!(
            view.drawn_bounds("settings-script-path-warning-2")
                .is_none(),
            "`cargo test` names no script and should not show a warning"
        );
    }

    #[gpui::test]
    fn render_scripts_ignores_paths_outside_checkout(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let (page, mut view) = app.add_window_view(|_, cx| SettingsPage::new(rt.clone(), None, cx));
        let view = &mut view;

        page.update(view, |page, cx| {
            page.scripts = Some(vec![
                // Must not trigger: Windows absolute path outside the checkout.
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-drive".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: "/tmp/repo".to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: r"C:\tools\lint.exe".to_owned(),
                },
                // Must not trigger: home-relative path outside the checkout.
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-home".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: "/tmp/repo".to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: "~/bin/x".to_owned(),
                },
                // Must not trigger: interpreter runs an absolute script outside the checkout.
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-interpreter-outside".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: "/tmp/repo".to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: "bash /tmp/check.sh".to_owned(),
                },
            ]);
            cx.notify();
        });
        view.run_until_parked_with_frame();

        assert!(
            view.drawn_bounds("settings-script-path-warning-0")
                .is_none(),
            r"`C:\tools\lint.exe` is outside the checkout and should not show a warning"
        );
        assert!(
            view.drawn_bounds("settings-script-path-warning-1")
                .is_none(),
            "`~/bin/x` is outside the checkout and should not show a warning"
        );
        assert!(
            view.drawn_bounds("settings-script-path-warning-2")
                .is_none(),
            "`bash /tmp/check.sh` runs a file outside the checkout and should not show a warning"
        );
    }

    #[gpui::test]
    fn render_scripts_ignores_inline_code_flags(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let (page, mut view) = app.add_window_view(|_, cx| SettingsPage::new(rt.clone(), None, cx));
        let view = &mut view;

        page.update(view, |page, cx| {
            page.scripts = Some(vec![
                // Must not trigger: inline code body is not a script path.
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-bash-inline".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: "/tmp/repo".to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: r#"bash -c "echo hi""#.to_owned(),
                },
                // Must not trigger: node eval body is not a script path.
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-node-inline".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: "/tmp/repo".to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: r#"node -e "console.log(1 + 2)""#.to_owned(),
                },
                // Must not trigger: `-m` selects a module, and its trailing argument is not a script.
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-python-module".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: "/tmp/repo".to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: "python -m http.server 8000".to_owned(),
                },
                // Must still trigger: an interpreter runs a checkout-relative script.
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-bash-file".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: "/tmp/repo".to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: "bash check.sh".to_owned(),
                },
            ]);
            cx.notify();
        });
        view.run_until_parked_with_frame();

        for (selector, command) in [
            ("settings-script-path-warning-0", r#"bash -c "echo hi""#),
            (
                "settings-script-path-warning-1",
                r#"node -e "console.log(1 + 2)""#,
            ),
        ] {
            assert!(
                view.drawn_bounds(selector).is_none(),
                "`{command}` uses inline code and should not show a warning"
            );
        }
        assert!(
            view.drawn_bounds("settings-script-path-warning-2")
                .is_none(),
            "`python -m http.server 8000` selects a module and should not show a warning"
        );
        assert!(
            view.drawn_bounds("settings-script-path-warning-3")
                .is_some(),
            "`bash check.sh` runs a checkout-relative script and should show a warning"
        );
    }

    #[gpui::test]
    fn native_approvals_refresh_after_replacement_and_cli_approval(app: &mut TestAppContext) {
        use zaino_protocol::ApprovalKind;
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
        );
        let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
        let entry = |kind, id: &str| zaino_protocol::PendingApproval {
            kind,
            id: id.into(),
            harness: "fixture".into(),
            store_path: "hooks/test.toml".into(),
            new: format!("echo {id}"),
            redacted: Some(false),
            old: None,
            old_not_compared: false,
        };
        *client.pending.lock().unwrap() = vec![
            entry(ApprovalKind::Hook, "old"),
            entry(ApprovalKind::McpServer, "server"),
            entry(ApprovalKind::GuardedSetting, "setting"),
            zaino_protocol::PendingApproval {
                redacted: Some(true),
                ..entry(ApprovalKind::Hook, "hidden")
            },
        ];
        let (page, mut view) = app.add_window_view(|_, cx| SettingsPage::new(rt.clone(), None, cx));
        let view = &mut view;
        page.update(view, |page, cx| {
            page.client = Some(client.clone());
            page.review_scripts(None, cx);
        });
        let pump = |view: &mut gpui::VisualTestContext| {
            view.run_until_parked_with_frame();
            rt.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
            view.run_until_parked_with_frame();
        };
        pump(view);
        for selector in [
            "approval-kind-0-Hook",
            "approval-kind-1-MCP server",
            "approval-kind-2-Guarded setting",
            "settings-script-path-hooks/test.toml",
            "settings-script-command-echo old",
            "settings-script-approve-0",
            "settings-script-approve-1",
            "settings-script-approve-2",
            "settings-script-incomplete-3",
        ] {
            assert!(view.drawn_bounds(selector).is_some(), "{selector}");
        }
        assert!(view.drawn_bounds("settings-script-approve-3").is_none());
        client.pending.lock().unwrap()[0] = entry(ApprovalKind::Hook, "changed");
        page.update(view, |page, cx| page.review_scripts(Some("old".into()), cx));
        pump(view);
        assert!(
            view.drawn_bounds("settings-script-command-echo changed")
                .is_some()
        );
        assert_eq!(client.pending.lock().unwrap().len(), 4);
        page.update(view, |page, cx| {
            page.review_scripts(Some("changed".into()), cx);
        });
        pump(view);
        assert_eq!(client.pending.lock().unwrap().len(), 3);
        assert!(
            view.drawn_bounds("settings-script-command-echo changed")
                .is_none()
        );
        rt.block_on(client.approve(vec!["server".into()])).unwrap();
        view.background_executor()
            .advance_clock(Duration::from_secs(5));
        pump(view);
        assert!(
            view.drawn_bounds("settings-script-command-echo server")
                .is_none()
        );
        assert!(
            view.drawn_bounds("settings-script-command-echo setting")
                .is_some()
        );
    }

    #[gpui::test]
    fn incomplete_script_has_warning_and_no_approval(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let (page, mut view) = app.add_window_view(|_, cx| SettingsPage::new(rt.clone(), None, cx));
        let view = &mut view;
        page.update(view, |page, cx| {
            let legacy = serde_json::json!({
                "id":"old", "harness":"workspace", "store_path":"zaino.toml",
                "old":null, "new":"echo old"
            });
            let mut hidden = legacy.clone();
            hidden["kind"] = serde_json::json!("workspace_script");
            hidden["redacted"] = serde_json::json!(true);
            hidden["new"] = serde_json::json!("echo [redacted]");
            let mut visible = hidden.clone();
            visible["redacted"] = serde_json::json!(false);
            visible["new"] = serde_json::json!("echo ok");
            let mut native = legacy.clone();
            native["harness"] = serde_json::json!("fixture");
            let mut empty = legacy.clone();
            empty["new"] = serde_json::json!("  ");
            page.scripts = Some(
                serde_json::from_value(serde_json::json!([legacy, hidden, visible, native, empty]))
                    .expect("scripts"),
            );
            cx.notify();
        });
        view.run_until_parked_with_frame();
        assert!(view.drawn_bounds("settings-script-incomplete-0").is_none());
        assert!(view.drawn_bounds("settings-script-incomplete-1").is_some());
        assert!(view.drawn_bounds("settings-script-approve-0").is_some());
        assert!(view.drawn_bounds("settings-script-approve-1").is_none());
        assert!(view.drawn_bounds("settings-script-approve-2").is_some());
        assert!(view.drawn_bounds("settings-script-approve-3").is_none());
        assert!(view.drawn_bounds("settings-script-approve-4").is_none());
        assert!(view.drawn_bounds("settings-script-incomplete-3").is_some());
        assert!(view.drawn_bounds("settings-script-incomplete-4").is_some());
    }

    #[gpui::test]
    fn render_scripts_escapes_pending_command_bidi_and_keeps_ascii(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let (page, mut view) = app.add_window_view(|_, cx| SettingsPage::new(rt.clone(), None, cx));
        let view = &mut view;

        page.update(view, |page, cx| {
            page.scripts = Some(vec![
                // Must catch: synthetic bidi-override (U+202E) in pending command.
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-bidi".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: "/tmp/repo".to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: "echo \u{202e}evil".to_owned(),
                },
                // Nearest safe value: plain ASCII command must stay unchanged.
                zaino_protocol::PendingApproval {
                    kind: zaino_protocol::ApprovalKind::WorkspaceScript,
                    redacted: Some(false),
                    id: "script-ascii".to_owned(),
                    harness: "workspace".to_owned(),
                    store_path: "/tmp/repo".to_owned(),
                    old: None,
                    old_not_compared: false,
                    new: "cargo test".to_owned(),
                },
            ]);
            cx.notify();
        });
        view.run_until_parked_with_frame();

        assert!(
            view.drawn_bounds("settings-script-command-echo \\u{202e}evil")
                .is_some(),
            "bidi-override pending command should render escaped"
        );
        assert!(
            view.drawn_bounds("settings-script-command-cargo test")
                .is_some(),
            "ASCII pending command should render unchanged"
        );
    }

    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn wait_loaded(
        rt: &Arc<Runtime>,
        page: &gpui::Entity<SettingsPage>,
        view: &mut gpui::VisualTestContext,
        workspaces: usize,
    ) {
        let deadline = test_support::deadline();
        loop {
            rt.block_on(tokio::task::yield_now());
            view.run_until_parked_with_frame();
            if page.read_with(view, |page, _| {
                page.model.workspaces().len() == workspaces && !page.busy
            }) {
                break;
            }
            assert!(Instant::now() < deadline, "Settings load timed out");
        }
    }

    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn wait_archive_idle(
        rt: &Arc<Runtime>,
        page: &gpui::Entity<SettingsPage>,
        view: &mut gpui::VisualTestContext,
    ) {
        let deadline = test_support::deadline();
        loop {
            rt.block_on(tokio::task::yield_now());
            view.run_until_parked_with_frame();
            if page.read_with(view, |page, _| !page.archive_busy) {
                break;
            }
            assert!(Instant::now() < deadline, "Workspace archive timed out");
        }
    }

    #[test]
    fn delete_and_confirmation_explanations_name_the_reason_and_keep_branch() {
        let delete = delete_explanation("wt-demo", "feat/demo");
        assert!(delete.contains("wt-demo"));
        assert!(delete.contains("The branch feat/demo stays."));
        assert!(delete.contains("Ignored files in the worktree are deleted too."));
        let hostile = delete_explanation("wt\u{202e}x", "feat/\u{1b}[2J");
        assert!(!hostile.contains(['\u{202e}', '\u{1b}']), "{hostile}");
        let both = confirmation_explanation(
            "worktree contains submodules and has uncommitted changes; confirmation required",
            "feat/demo",
        );
        assert!(both.contains("submodules"), "{both}");
        assert!(both.contains("uncommitted changes"), "{both}");

        let dirty = confirmation_explanation(
            "worktree has uncommitted changes; confirmation required",
            "feat/demo",
        );
        assert!(dirty.contains("uncommitted changes"));
        assert!(dirty.contains("The branch feat/demo stays."));

        let submodules = confirmation_explanation(
            "worktree contains submodules; confirmation required",
            "feat/demo",
        );
        assert!(submodules.contains("submodules"));
        assert!(submodules.contains("The branch feat/demo stays."));

        let broken = confirmation_explanation(
            "worktree Git data is missing and Zaino cannot check for uncommitted changes; confirmation required",
            "feat/demo",
        );
        assert!(
            broken.contains("Git data of this worktree is missing"),
            "{broken}"
        );
        assert!(
            broken.contains("cannot check for uncommitted changes"),
            "{broken}"
        );
        assert!(broken.contains("The branch feat/demo stays."));
    }

    #[gpui::test]
    fn only_managed_worktrees_offer_archive_and_refusal_needs_a_second_hold(
        app: &mut TestAppContext,
    ) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
        let normal = rt
            .block_on(client.workspace_add(zaino_protocol::WorkspaceAddParams {
                path: "/work/normal".to_owned(),
                confirmed_common_dir: None,
            }))
            .expect("normal workspace")
            .workspace;
        let managed = client.add_managed_worktree("/work/root/checkout", "wt-demo", "feat/demo");
        client.require_workspace_archive_confirmation(
            &managed.id,
            "worktree has uncommitted changes; confirmation required",
        );
        let session = rt
            .block_on(client.session_create(zaino_protocol::SessionCreateParams {
                workspace_id: managed.id.clone(),
                title: Some("Work".to_owned()),
                harness: zaino_protocol::HarnessKind::DEFAULT.as_str().to_owned(),
                role: None,
                model: None,
            }))
            .expect("session")
            .session;
        let (page, mut view) = app.add_window_view(|_, cx| {
            let mut page = SettingsPage::new(rt.clone(), None, cx);
            page.connect(client.clone(), cx);
            page
        });
        let view = &mut view;
        wait_loaded(&rt, &page, view, 2);

        let normal_archive: &'static str = format!("settings-archive-{}", normal.id).leak();
        let managed_card: &'static str = format!("settings-worktree-{}", managed.id).leak();
        let managed_archive: &'static str = format!("settings-archive-{}", managed.id).leak();
        let feedback_selector: &'static str =
            format!("settings-archive-feedback-{}", managed.id).leak();
        assert!(view.drawn_bounds(normal_archive).is_none());
        assert!(view.drawn_bounds(managed_card).is_some());
        let archive_bounds = view.drawn_bounds(managed_archive).expect("archive button");
        view.simulate_click(archive_bounds.center(), gpui::Modifiers::default());
        view.run_until_parked_with_frame();
        page.read_with(view, |page, _| {
            assert!(!page.archive.as_ref().expect("archive flow").force);
            assert!(page.archive_feedback.is_none());
        });

        page.update(view, SettingsPage::archive_hold_completed);
        wait_archive_idle(&rt, &page, view);
        page.read_with(view, |page, _| {
            assert_eq!(page.archive.as_ref().map(|flow| flow.force), Some(true));
            let feedback = page.archive_feedback.as_ref().expect("refusal feedback");
            assert_eq!(feedback.workspace_id, managed.id);
            assert!(feedback.text.contains("worktree has uncommitted changes"));
            assert!(
                feedback
                    .text
                    .contains("The worktree /work/root/checkout and its sessions stay on disk.")
            );
            assert!(feedback.text.contains("The branch feat/demo stays."));
            assert!(page.model.workspaces().iter().any(|ws| ws.id == managed.id));
        });
        assert!(view.drawn_bounds(feedback_selector).is_some());
        let calls = client.workspace_archive_calls();
        assert_eq!(calls.len(), 1);
        assert!(!calls[0].force);

        page.update(view, SettingsPage::archive_hold_completed);
        wait_archive_idle(&rt, &page, view);
        page.read_with(view, |page, _| {
            assert!(page.archive.is_none());
            assert!(page.archive_feedback.is_none());
            assert!(!page.model.workspaces().iter().any(|ws| ws.id == managed.id));
        });
        assert!(view.drawn_bounds(managed_card).is_none());
        let calls = client.workspace_archive_calls();
        assert_eq!(calls.len(), 2);
        assert!(calls[1].force);
        assert!(
            !rt.block_on(client.workspace_list())
                .expect("list")
                .workspaces
                .iter()
                .any(|ws| ws.id == managed.id)
        );
        let sessions = rt
            .block_on(client.session_list(zaino_protocol::SessionListParams {
                workspace_id: Some(managed.id.clone()),
                include_archived: true,
            }))
            .expect("sessions")
            .sessions;
        assert!(
            sessions
                .iter()
                .any(|entry| entry.id == session.id && entry.archived)
        );
    }

    #[gpui::test]
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn refused_cancelled_and_partial_archive_show_what_stays_on_disk(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
        let managed = client.add_managed_worktree("/work/root/checkout", "wt-demo", "feat/demo");
        let (page, mut view) = app.add_window_view(|_, cx| {
            let mut page = SettingsPage::new(rt.clone(), None, cx);
            page.connect(client.clone(), cx);
            page
        });
        let view = &mut view;
        wait_loaded(&rt, &page, view, 1);
        let feedback_selector: &'static str =
            format!("settings-archive-feedback-{}", managed.id).leak();

        for (index, (message, expected)) in [
            (
                "Sessions archived, worktree archive incomplete: worktree is locked",
                "Sessions are archived and keep their history.",
            ),
            ("archive cancelled", "Archive cancelled."),
        ]
        .into_iter()
        .enumerate()
        {
            let expected_calls = index + 1;
            let response = client.hold_workspace_archive();
            page.update(view, |page, cx| {
                page.request_archive(&managed.id, cx);
                page.archive_hold_completed(cx);
            });
            let deadline = test_support::deadline();
            while client.workspace_archive_calls().len() < expected_calls {
                rt.block_on(tokio::task::yield_now());
                view.run_until_parked_with_frame();
                assert!(Instant::now() < deadline, "archive request did not start");
            }
            assert!(
                response
                    .send(Err(crate::daemon_client::DaemonClientError::Rpc {
                        code: zaino_protocol::DOMAIN_ERROR,
                        message: message.to_owned(),
                        data: None,
                    }))
                    .is_ok()
            );
            wait_archive_idle(&rt, &page, view);
            page.read_with(view, |page, _| {
                let feedback = page
                    .archive_feedback(&managed.id)
                    .expect("failure feedback");
                assert!(feedback.contains(expected), "{feedback}");
                assert!(feedback.contains("/work/root/checkout"), "{feedback}");
                assert!(
                    feedback.contains("The branch feat/demo stays."),
                    "{feedback}"
                );
                assert!(page.model.workspaces().iter().any(|ws| ws.id == managed.id));
            });
            assert!(view.drawn_bounds(feedback_selector).is_some());
            assert!(
                rt.block_on(client.workspace_list())
                    .expect("list")
                    .workspaces
                    .iter()
                    .any(|ws| ws.id == managed.id)
            );
        }
    }

    fn script_event(
        operation: &str,
        event: zaino_protocol::ScriptOutputEvent,
    ) -> zaino_protocol::ScriptOutputNotification {
        zaino_protocol::ScriptOutputNotification {
            operation_id: operation.to_owned(),
            workspace_id: "ws\u{202e}".to_owned(),
            script: zaino_protocol::WorkspaceScript::Check,
            event,
        }
    }

    #[gpui::test]
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn parallel_and_silent_scripts_keep_their_own_card_and_cancel(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
        let (page, mut view) = app.add_window_view(|_, cx| {
            let mut page = SettingsPage::new(rt.clone(), None, cx);
            page.connect(client.clone(), cx);
            page
        });
        let view = &mut view;
        view.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(4000.0)));
        page.update(view, |page, cx| {
            use zaino_protocol::ScriptOutputEvent::{Started, Stdout};
            page.apply_script_output(script_event("op-silent", Started), cx);
            page.apply_script_output(script_event("op-loud", Started), cx);
            for text in ["one\n", "two\u{1b}[2J\r\n"] {
                let event = Stdout {
                    text: text.to_owned(),
                };
                page.apply_script_output(script_event("op-loud", event), cx);
            }
        });
        view.run_until_parked_with_frame();
        assert!(view.drawn_bounds("settings-script-run-op-silent").is_some());
        assert!(view.drawn_bounds("settings-script-run-op-loud").is_some());
        let cancel = view
            .drawn_bounds("settings-script-cancel-op-silent")
            .expect("cancel silent script");
        view.simulate_click(cancel.center(), gpui::Modifiers::default());
        let deadline = test_support::deadline();
        while client.workspace_cancel_calls().is_empty() {
            rt.block_on(tokio::task::yield_now());
            view.run_until_parked_with_frame();
            assert!(Instant::now() < deadline, "cancel request did not run");
        }
        assert_eq!(client.workspace_cancel_calls()[0].operation_id, "op-silent");
        page.read_with(view, |page, _| {
            let outputs: Vec<_> = page
                .script_runs
                .iter()
                .map(|run| (run.output.as_str(), run.cancel_requested))
                .collect();
            assert_eq!(outputs, [("", true), ("one\ntwo\u{1b}[2J\r\n", false)]);
        });
    }

    #[gpui::test]
    fn script_output_scrolls_and_follows_the_last_line(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let (page, mut view) = app.add_window_view(|_, cx| SettingsPage::new(rt.clone(), None, cx));
        let view = &mut view;
        view.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(4000.0)));
        for chunk in 0..3 {
            page.update(view, |page, cx| {
                let text = (0..40).fold(String::new(), |text, line| {
                    format!("{text}{chunk}:{line}\n")
                });
                let event = zaino_protocol::ScriptOutputEvent::Stdout { text };
                page.apply_script_output(script_event("op", event), cx);
            });
            view.run_until_parked_with_frame();
            view.update(|window, _| crate::ui::full_redraw(window));
            view.run_until_parked_with_frame();
            let output = view
                .drawn_bounds("settings-script-output")
                .expect("output box");
            let last = view
                .drawn_bounds("settings-script-output-end-op")
                .expect("last line");
            assert!(output.size.height <= gpui::px(200.0));
            assert!(
                last.top() >= output.top() && last.bottom() <= output.bottom(),
                "last line {last:?} is outside {output:?}"
            );
        }
    }

    #[gpui::test]
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn running_workspace_script_shows_output_exit_code_and_cancel(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let client = Arc::new(crate::daemon_client::MockDaemonClient::new());
        let workspace = rt
            .block_on(client.workspace_add(zaino_protocol::WorkspaceAddParams {
                path: "/work/repo".to_owned(),
                confirmed_common_dir: None,
            }))
            .expect("workspace")
            .workspace;
        let (page, mut view) = app.add_window_view(|_, cx| {
            let mut page = SettingsPage::new(rt.clone(), None, cx);
            page.connect(client.clone(), cx);
            page
        });
        let view = &mut view;
        wait_loaded(&rt, &page, view, 1);

        page.update(view, |page, cx| {
            page.apply_script_output(
                zaino_protocol::ScriptOutputNotification {
                    operation_id: "workspace-op-1".to_owned(),
                    workspace_id: workspace.id.clone(),
                    script: zaino_protocol::WorkspaceScript::Check,
                    event: zaino_protocol::ScriptOutputEvent::Stdout {
                        text: "check-started\n".to_owned(),
                    },
                },
                cx,
            );
        });
        view.run_until_parked_with_frame();
        assert!(view.drawn_bounds("settings-script-card").is_some());
        assert!(view.drawn_bounds("settings-script-output").is_some());
        assert!(view.drawn_bounds("settings-script-status").is_some());
        let cancel = view
            .drawn_bounds("settings-script-cancel")
            .expect("cancel button");
        view.simulate_click(cancel.center(), gpui::Modifiers::default());
        let deadline = test_support::deadline();
        while client.workspace_cancel_calls().is_empty() {
            rt.block_on(tokio::task::yield_now());
            view.run_until_parked_with_frame();
            assert!(Instant::now() < deadline, "cancel request did not run");
        }
        assert_eq!(
            client.workspace_cancel_calls()[0].operation_id,
            "workspace-op-1"
        );
        page.read_with(view, |page, _| {
            let run = page.script_runs.first().expect("script run");
            assert_eq!(run.output, "check-started\n");
            assert!(
                page.script_runs
                    .first()
                    .is_some_and(|run| run.cancel_requested)
            );
        });

        page.update(view, |page, cx| {
            page.apply_script_output(
                zaino_protocol::ScriptOutputNotification {
                    operation_id: "workspace-op-1".to_owned(),
                    workspace_id: workspace.id.clone(),
                    script: zaino_protocol::WorkspaceScript::Check,
                    event: zaino_protocol::ScriptOutputEvent::Finished {
                        exit_code: Some(7),
                        error: None,
                    },
                },
                cx,
            );
        });
        view.run_until_parked_with_frame();
        page.read_with(view, |page, _| {
            let run = page.script_runs.first().expect("script run");
            let finished = run.finished.as_ref().expect("finished");
            assert_eq!(finished.exit_code, Some(7));
            assert!(!run.cancel_requested);
        });
    }
}
