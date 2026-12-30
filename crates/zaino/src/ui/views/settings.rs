//! Settings page (`DESIGN.md` §4.9, §15.4).

use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, EventEmitter, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

use crate::daemon_client::{DaemonClient, DaemonClientError, RtkAction};
use crate::editor;
use crate::model::settings::UiScale;
use crate::model::workspaces::DaemonId;
use crate::model::{
    ClientSaveQueue, ClientSettings, EditorPreset, SaveFinish, SaveStart, SettingsField,
    SettingsViewModel,
};
use crate::theme::{colors, layout};
use zaino_protocol::escape_terminal_text;

mod add_daemon;
mod approvals;
mod client_settings;
use client_settings::General;
mod daemon;
mod draft;
mod relay;
mod render;
mod rtk;
mod scripts;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_add_daemon;
mod workspaces;

use approvals::ApprovalRefresh;
use rtk::RtkView;
use scripts::ScriptRunView;
use workspaces::{
    ArchiveFeedback, ArchiveFlow, PendingWorkspaceConfirm, workspace_confirm_display_lines,
};

/// Text and item the shell shows in the hold-to-delete overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HoldDeleteRequest {
    pub(crate) title: String,
    pub(crate) explanation: String,
    pub(crate) item_name: String,
    pub(crate) branch: String,
}

/// Events sent from the Settings page to the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SettingsEvent {
    Destinations(Vec<crate::model::settings::RemoteDaemon>),
    /// A new remote Daemon was added by the user; spawn and connect it immediately.
    DaemonAdded(crate::model::settings::RemoteDaemon),
    /// A remote Daemon was removed by the user; disconnect and drop it without touching the remote Machine.
    DaemonRemoved(String),
    RestartRequested,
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
    /// The Settings save bar appeared, disappeared, or changed height.
    SaveBarChanged,
    /// The Daemon archived a worktree Workspace; update the sidebar and tabs.
    WorkspaceArchived {
        /// Archived Workspace identifier.
        workspace_id: String,
        /// Display name used in the toast.
        name: String,
    },
}

impl EventEmitter<SettingsEvent> for SettingsPage {}

/// Focus handles for Settings navigation and text fields.
pub(crate) struct SettingsFocus {
    daemons: FocusHandle,
    approvals: FocusHandle,
    machine: FocusHandle,
    remote: FocusHandle,
    search_root: FocusHandle,
    workspace_path: FocusHandle,
    custom_template: FocusHandle,
    remote_template: FocusHandle,
    relay_ssh_destination: FocusHandle,
    relay_editor_url: FocusHandle,
}

impl SettingsFocus {
    fn new(cx: &mut Context<SettingsPage>) -> Self {
        Self {
            daemons: cx.focus_handle().tab_stop(true),
            approvals: cx.focus_handle(),
            machine: cx.focus_handle().tab_stop(true),
            remote: cx.focus_handle().tab_stop(true),
            search_root: cx.focus_handle().tab_stop(true),
            workspace_path: cx.focus_handle().tab_stop(true),
            custom_template: cx.focus_handle().tab_stop(true),
            remote_template: cx.focus_handle().tab_stop(true),
            relay_ssh_destination: cx.focus_handle().tab_stop(true),
            relay_editor_url: cx.focus_handle().tab_stop(true),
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
    pub(crate) section: Section,
    pub(crate) compact: bool,
    peers: Vec<gpui::WeakEntity<Self>>,
    last_seen: Option<std::time::Instant>,
    saved_general: General,
    saving_general: Option<General>,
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
    relay: relay::Panel,
    busy: bool,
    daemon: DaemonId,
    workspace_add_seq: u64,
    workspace_add_busy: bool,
    workspace_confirm: Option<PendingWorkspaceConfirm>,
    archive: Option<ArchiveFlow>,
    archive_busy: bool,
    archive_seq: u64,
    archive_feedback: Option<ArchiveFeedback>,
    save_bar_top: std::rc::Rc<std::cell::Cell<Option<gpui::Pixels>>>,
    /// One entry per script operation, oldest first.
    script_runs: Vec<ScriptRunView>,
    approval_refresh: ApprovalRefresh,
    scripts: Option<Vec<zaino_protocol::PendingApproval>>,
    rtk: RtkView,
    rtk_status: Option<tokio::task::AbortHandle>,
    save_queue: ClientSaveQueue,
    add_daemon: Option<add_daemon::AddDaemonState>,
    remove_confirm: Option<add_daemon::RemoveDaemonConfirm>,
    ssh_probe: Option<add_daemon::SshProbeFn>,
    relay_editor: Option<daemon::RelayEditorDraft>,
    shell_hosts_dialogs: bool,
    pill_clearance: f32,
}

impl Drop for SettingsPage {
    fn drop(&mut self) {
        self.cancel_rtk_status();
    }
}

impl SettingsPage {
    pub(crate) fn save_bar_top(&self) -> Option<gpui::Pixels> {
        self.save_bar_top.get()
    }

    pub(crate) fn set_connections(
        &mut self,
        connections: gpui::Entity<crate::ui::shell::daemons::Connections>,
        pages: &[gpui::Entity<Self>],
        cx: &mut Context<Self>,
    ) {
        self.peers = pages.iter().map(gpui::Entity::downgrade).collect();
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
        self.saved_general.clone_from(&local.saved_general);
        self.saving_general.clone_from(&local.saving_general);
        self.client_settings_writable = local.client_settings_writable;
        self.model
            .set_client_settings(local.model.client_settings().clone());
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
            section: Section::General,
            saved_general: General::default(),
            saving_general: None,
            local: None,
            compact: false,
            peers: Vec::new(),
            last_seen: None,
            host_paths: None,
            connections: None,
            progress_subscriptions: Vec::new(),
            rt,
            model,
            focus: SettingsFocus::new(cx),
            client: None,
            settings_path,
            client_settings_writable: false,
            relay: relay::Panel::default(),
            busy: false,
            daemon: DaemonId::default(),
            workspace_add_seq: 0,
            workspace_add_busy: false,
            workspace_confirm: None,
            archive: None,
            archive_busy: false,
            archive_seq: 0,
            archive_feedback: None,
            save_bar_top: std::rc::Rc::new(std::cell::Cell::new(None)),
            script_runs: Vec::new(),
            rtk: RtkView::Pending("Disconnected"),
            approval_refresh: ApprovalRefresh::default(),
            scripts: None,
            rtk_status: None,
            save_queue: ClientSaveQueue::default(),
            add_daemon: None,
            remove_confirm: None,
            ssh_probe: None,
            relay_editor: None,
            shell_hosts_dialogs: false,
            pill_clearance: 0.,
        }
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
        self.relay = relay::Panel::default();
        self.client = Some(client);
        self.run_rtk(RtkAction::Status, cx);
        self.reload(cx);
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
            self.publish_general(cx);
        }
        cx.notify();
    }
}

fn daemon_error_message(error: &DaemonClientError) -> String {
    match error {
        DaemonClientError::Rpc { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Section {
    General,
    Daemons,
    Daemon(usize),
    Workspaces,
    Approvals,
}
