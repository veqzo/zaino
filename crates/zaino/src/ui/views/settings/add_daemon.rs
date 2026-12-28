//! "Add Daemon" and "Remove Daemon" dialogs (`DESIGN.md` §4.12, §15.4).

use std::sync::Arc;

use gpui::{
    Context, Div, FocusHandle, InteractiveElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};
use tokio::sync::oneshot;

use super::SettingsPage;
pub(crate) use crate::daemon_client::ssh::SshProbeFn;
use crate::daemon_client::ssh::{
    default_ssh_probe, format_probe_success, ssh_destination_host, validate_ssh_destination,
};
use crate::model::settings::{RemoteDaemon, RemoteTransport};
use crate::theme::{colors, unit};
use crate::ui::components::{Activation, Button, Dialog, DialogKind, button};
use crate::ui::text_input::text_field;

const ALREADY_ADDED_MESSAGE: &str =
    "This Daemon is already added. Remove it first or use a different destination.";
const ADD_DIALOG_WIDTH: f32 = 440.0;
const REMOVE_DIALOG_WIDTH: f32 = 460.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ProbeStatus {
    Idle,
    Connecting,
    Found(String),
    Error(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProbeStart {
    FocusLoss,
    Enter,
    Submit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProbeRun {
    NotRun,
    Running { for_submit: bool },
    Tested,
}

pub(super) struct AddDaemonState {
    pub(super) destination: String,
    pub(super) name: String,
    name_edited: bool,
    pub(super) status: ProbeStatus,
    probe_seq: u64,
    probe_task: Option<gpui::Task<()>>,
    probe_abort: Option<tokio::task::AbortHandle>,
    probe: ProbeRun,
    dest_focus: FocusHandle,
    name_focus: FocusHandle,
    dest_was_focused: bool,
    focus_pending: bool,
    return_focus: Option<FocusHandle>,
}

impl Drop for AddDaemonState {
    fn drop(&mut self) {
        self.cancel_probe();
    }
}

impl AddDaemonState {
    fn transport(&self) -> RemoteTransport {
        RemoteTransport::SshBridge {
            destination: self.destination.trim().to_owned(),
        }
    }

    fn new(return_focus: Option<FocusHandle>, cx: &mut Context<SettingsPage>) -> Self {
        Self {
            destination: String::new(),
            name: String::new(),
            name_edited: false,
            status: ProbeStatus::Idle,
            probe_seq: 0,
            probe_task: None,
            probe_abort: None,
            probe: ProbeRun::NotRun,
            dest_focus: cx.focus_handle().tab_stop(true),
            name_focus: cx.focus_handle().tab_stop(true),
            dest_was_focused: false,
            focus_pending: true,
            return_focus,
        }
    }

    fn cancel_probe(&mut self) {
        self.probe_seq = self.probe_seq.wrapping_add(1);
        self.probe_task = None;
        if let Some(handle) = self.probe_abort.take() {
            handle.abort();
        }
    }

    pub(super) fn can_submit(&self) -> bool {
        !matches!(&self.status, ProbeStatus::Error(msg) if msg == ALREADY_ADDED_MESSAGE)
            && !self.name.trim().is_empty()
            && validate_ssh_destination(self.destination.trim()).is_ok()
    }
}

pub(super) struct RemoveDaemonConfirm {
    pub(super) destination: String,
    pub(super) name: String,
    focus: FocusHandle,
    focus_pending: bool,
}

impl SettingsPage {
    /// Marks whether the enclosing `ZainoShell` renders daemon dialogs at the window layer.
    pub(crate) fn set_shell_hosts_dialogs(&mut self, hosted: bool) {
        self.shell_hosts_dialogs = hosted;
    }

    /// Returns the Local page that owns daemon dialog state, if this is a remote page.
    pub(crate) fn dialog_owner(&self) -> Option<gpui::Entity<Self>> {
        self.local.clone()
    }

    /// Returns whether an Add Daemon or Remove Daemon dialog is open on this page.
    pub(crate) fn has_daemon_dialog(&self) -> bool {
        self.add_daemon.is_some() || self.remove_confirm.is_some()
    }

    /// Closes any daemon dialog targeting `destination` so none stays open after removal.
    pub(crate) fn clear_daemon_dialogs_for(&mut self, destination: &str, cx: &mut Context<Self>) {
        let mut changed = false;
        if self
            .remove_confirm
            .as_ref()
            .is_some_and(|confirm| confirm.destination == destination)
        {
            self.remove_confirm = None;
            changed = true;
        }
        if let Some(state) = &mut self.add_daemon {
            state.cancel_probe();
            self.add_daemon = None;
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    /// Renders open Add Daemon / Remove Daemon dialogs owned by this page.
    pub(crate) fn render_daemon_dialogs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Dialog> {
        let mut dialogs = Vec::new();
        if let Some(dialog) = self.render_add_daemon_dialog(window, cx) {
            dialogs.push(dialog);
        }
        if let Some(dialog) = self.render_remove_daemon_dialog(window, cx) {
            dialogs.push(dialog);
        }
        dialogs
    }

    /// Replaces the SSH probe function (used by tests to avoid real SSH connections).
    #[cfg(test)]
    pub(crate) fn set_ssh_probe_for_test(&mut self, probe: SshProbeFn) {
        self.ssh_probe = Some(probe);
    }

    /// Opens the Add Daemon dialog in a fixed state for screenshot capture.
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn set_add_daemon_screenshot_state(
        &mut self,
        destination: &str,
        name: &str,
        found: Option<&str>,
        error: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut state = AddDaemonState::new(window.focused(cx), cx);
        destination.clone_into(&mut state.destination);
        name.clone_into(&mut state.name);
        state.name_edited = true;
        state.focus_pending = false;
        state.probe = if found.is_some() || error.is_some() {
            ProbeRun::Tested
        } else {
            ProbeRun::NotRun
        };
        state.status = match (found, error) {
            (Some(msg), _) => ProbeStatus::Found(msg.to_owned()),
            (_, Some(msg)) => ProbeStatus::Error(msg.to_owned()),
            _ => ProbeStatus::Idle,
        };
        self.remove_confirm = None;
        self.add_daemon = Some(state);
        cx.notify();
    }

    /// Test helper to read current per-device Client settings.
    #[cfg(test)]
    pub(crate) fn model_client_settings_for_test(&self) -> crate::model::ClientSettings {
        self.model.client_settings().clone()
    }

    /// Test helper to replace current per-device Client settings.
    #[cfg(test)]
    pub(crate) fn set_client_settings_for_test(
        &mut self,
        settings: crate::model::ClientSettings,
        cx: &mut Context<Self>,
    ) {
        self.model.set_client_settings(settings);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn add_daemon_name_for_test(&self) -> String {
        self.add_daemon.as_ref().unwrap().name.clone()
    }

    /// Returns whether the Add Daemon dialog is open.
    #[cfg(test)]
    pub(crate) fn add_daemon_open(&self) -> bool {
        self.add_daemon.is_some()
    }

    /// Opens the Add Daemon dialog on the Local Settings page.
    pub(crate) fn open_add_daemon_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(local) = self.local.clone() {
            local.update(cx, |page, cx| page.open_add_daemon_dialog(window, cx));
            return;
        }
        let return_focus = window.focused(cx);
        self.remove_confirm = None;
        self.add_daemon = Some(AddDaemonState::new(return_focus, cx));
        cx.notify();
    }

    /// Closes the Add Daemon dialog and cancels any running SSH probe.
    pub(crate) fn close_add_daemon_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut state) = self.add_daemon.take() else {
            return;
        };
        state.cancel_probe();
        if let Some(prev) = state.return_focus.take() {
            window.focus(&prev, cx);
        }
        cx.notify();
    }

    fn daemon_exists(&self, destination: &str) -> bool {
        self.model
            .client_settings()
            .daemons
            .iter()
            .any(|entry| entry.transport.id() == destination)
    }

    pub(super) fn set_add_daemon_destination(&mut self, raw: String, cx: &mut Context<Self>) {
        let already_added = self.daemon_exists(raw.trim());
        let Some(state) = &mut self.add_daemon else {
            return;
        };
        state.cancel_probe();
        state.probe = ProbeRun::NotRun;
        state.destination = raw;
        if !state.name_edited {
            state.name = ssh_destination_host(&state.destination);
        }
        let destination = state.destination.trim().to_owned();
        if destination.is_empty() {
            state.status = ProbeStatus::Idle;
        } else if let Err(msg) = validate_ssh_destination(&destination) {
            state.status = ProbeStatus::Error(msg.to_owned());
        } else if already_added {
            state.status = ProbeStatus::Error(ALREADY_ADDED_MESSAGE.to_owned());
        } else {
            state.status = ProbeStatus::Idle;
        }
        cx.notify();
    }

    fn on_add_daemon_destination_blur(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = &self.add_daemon else {
            return;
        };
        if state.probe != ProbeRun::NotRun || !matches!(state.status, ProbeStatus::Idle) {
            return;
        }
        self.start_add_daemon_probe(ProbeStart::FocusLoss, window, cx);
    }

    pub(super) fn enter_add_daemon_destination(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = &self.add_daemon else {
            return;
        };
        match state.status {
            ProbeStatus::Found(_) => self.submit_add_daemon(window, cx),
            ProbeStatus::Connecting => {}
            ProbeStatus::Error(_) if state.probe != ProbeRun::Tested => {}
            _ => self.start_add_daemon_probe(ProbeStart::Enter, window, cx),
        }
    }

    fn start_add_daemon_probe(
        &mut self,
        start: ProbeStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = &self.add_daemon else {
            return;
        };
        let destination = state.destination.trim().to_owned();
        let ready = match state.status {
            ProbeStatus::Idle => state.probe == ProbeRun::NotRun,
            ProbeStatus::Error(_) => {
                state.probe == ProbeRun::Tested && start != ProbeStart::FocusLoss
            }
            _ => false,
        };
        if !ready
            || destination.is_empty()
            || validate_ssh_destination(&destination).is_err()
            || self.daemon_exists(&destination)
        {
            return;
        }
        let Some(state) = &mut self.add_daemon else {
            return;
        };
        state.cancel_probe();
        state.probe = ProbeRun::Running {
            for_submit: start == ProbeStart::Submit,
        };
        state.status = ProbeStatus::Connecting;
        let seq = state.probe_seq;
        let target = state.transport();
        let ssh_probe = self.ssh_probe.clone();
        let rt = Arc::clone(&self.rt);
        let task = cx.spawn_in(window, async move |this, cx| {
            let (tx, rx) = oneshot::channel();
            let abort = rt
                .spawn(async move {
                    let result = match target {
                        RemoteTransport::SshBridge { destination } => {
                            let probe = ssh_probe.unwrap_or_else(|| Arc::new(default_ssh_probe));
                            probe(destination).await
                        }
                    };
                    drop(tx.send(result));
                })
                .abort_handle();
            let keep_going = this
                .update(cx, |page, _| {
                    let Some(state) = &mut page.add_daemon else {
                        abort.abort();
                        return false;
                    };
                    if state.probe_seq != seq {
                        abort.abort();
                        return false;
                    }
                    state.probe_abort = Some(abort.clone());
                    true
                })
                .unwrap_or(false);
            if !keep_going {
                abort.abort();
                return;
            }
            let Ok(outcome) = rx.await else {
                return;
            };
            drop(this.update_in(cx, |page, window, cx| {
                let auto_submit = {
                    let Some(state) = &mut page.add_daemon else {
                        return;
                    };
                    if state.probe_seq != seq {
                        return;
                    }
                    state.probe_abort = None;
                    let succeeded = outcome.is_ok();
                    let auto =
                        succeeded && matches!(state.probe, ProbeRun::Running { for_submit: true });
                    state.probe = ProbeRun::Tested;
                    state.status = match outcome {
                        Ok(init) => ProbeStatus::Found(format_probe_success(&init)),
                        Err(err) => ProbeStatus::Error(err.message().to_owned()),
                    };
                    cx.notify();
                    auto
                };
                if auto_submit {
                    page.submit_add_daemon(window, cx);
                }
            }));
        });
        state.probe_task = Some(task);
        cx.notify();
    }

    pub(super) fn set_add_daemon_name(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(state) = &mut self.add_daemon else {
            return;
        };
        state.name_edited = true;
        state.name = name;
        cx.notify();
    }

    pub(super) fn submit_add_daemon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = &self.add_daemon else {
            return;
        };
        if !state.can_submit() {
            return;
        }
        if matches!(state.status, ProbeStatus::Connecting) {
            // A click that moves focus off the destination starts a blur test first.
            if let Some(state) = &mut self.add_daemon {
                state.probe = ProbeRun::Running { for_submit: true };
            }
            return;
        }
        if !matches!(state.status, ProbeStatus::Found(_)) {
            self.start_add_daemon_probe(ProbeStart::Submit, window, cx);
            return;
        }
        let entry = RemoteDaemon {
            transport: state.transport(),
            label: state.name.trim().to_owned(),
        };
        if self.add_remote_daemon(entry, cx).is_err() {
            if let Some(state) = &mut self.add_daemon {
                state.probe = ProbeRun::NotRun;
                state.status = ProbeStatus::Error(ALREADY_ADDED_MESSAGE.to_owned());
            }
            cx.notify();
            return;
        }
        self.close_add_daemon_dialog(window, cx);
    }

    /// Requests confirmation before removing a remote Daemon. Local has no Remove action.
    pub(crate) fn request_remove_daemon(
        &mut self,
        destination: String,
        name: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(local) = self.local.clone() {
            local.update(cx, |page, cx| {
                page.request_remove_daemon(destination, name, cx);
            });
            return;
        }
        self.add_daemon = None;
        self.remove_confirm = Some(RemoveDaemonConfirm {
            destination,
            name,
            focus: cx.focus_handle().tab_stop(true),
            focus_pending: true,
        });
        cx.notify();
    }

    fn cancel_remove_daemon(&mut self, cx: &mut Context<Self>) {
        if self.remove_confirm.take().is_some() {
            cx.notify();
        }
    }

    fn confirm_remove_daemon(&mut self, cx: &mut Context<Self>) {
        let Some(confirm) = self.remove_confirm.take() else {
            return;
        };
        self.remove_remote_daemon(&confirm.destination, cx);
        cx.notify();
    }

    pub(super) fn render_add_daemon_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Dialog> {
        let (
            destination,
            name,
            status,
            can_submit,
            dest_focus,
            name_focus,
            focus_pending,
            lost_focus,
        ) = {
            let state = self.add_daemon.as_mut()?;
            let pending = state.focus_pending;
            state.focus_pending = false;
            let focused = state.dest_focus.is_focused(window);
            let lost_focus = state.dest_was_focused && !focused;
            state.dest_was_focused = focused;
            (
                state.destination.clone(),
                state.name.clone(),
                state.status.clone(),
                state.can_submit(),
                state.dest_focus.clone(),
                state.name_focus.clone(),
                pending,
                lost_focus,
            )
        };
        if focus_pending {
            window.focus(&dest_focus, cx);
            if let Some(state) = &mut self.add_daemon {
                state.dest_was_focused = true;
            }
        }
        if lost_focus {
            cx.defer_in(window, |page, window, cx| {
                page.on_add_daemon_destination_blur(window, cx);
            });
        }
        let page_dest = cx.entity();
        let page_name = cx.entity();
        let page_scrim = cx.weak_entity();
        let body = div()
            .flex()
            .flex_col()
            .gap(unit(16.))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .text_size(unit(18.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(colors::TEXT.to_hsla())
                    .child("Add Daemon"),
            )
            .child(dialog_input_field(
                "add-daemon-destination",
                "SSH destination",
                &destination,
                "me@build-server",
                &dest_focus,
                move |text, _, cx| {
                    let text = text.to_owned();
                    page_dest.update(cx, |page, cx| {
                        page.set_add_daemon_destination(text, cx);
                    });
                },
            ))
            .child(dialog_input_field(
                "add-daemon-name",
                "Name in Zaino",
                &name,
                "build-server",
                &name_focus,
                move |text, _, cx| {
                    let text = text.to_owned();
                    page_name.update(cx, |page, cx| {
                        page.set_add_daemon_name(text, cx);
                    });
                },
            ))
            .child(render_probe_status(&status))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(unit(8.))
                    .pt(unit(4.))
                    .child(
                        button("add-daemon-cancel", Button::Quiet, true, window, cx)
                            .debug_selector(|| "add-daemon-cancel".into())
                            .on_click(cx.listener(|page, _, window, cx| {
                                page.close_add_daemon_dialog(window, cx);
                            }))
                            .child("Cancel"),
                    )
                    .child(
                        button("add-daemon-submit", Button::Primary, can_submit, window, cx)
                            .debug_selector(|| "add-daemon-submit".into())
                            .when_enabled(can_submit, |btn| {
                                btn.on_click(cx.listener(|page, _, window, cx| {
                                    page.submit_add_daemon(window, cx);
                                }))
                            })
                            .child("Add Daemon"),
                    ),
            );
        Some(Dialog {
            kind: DialogKind::AddDaemon,
            cancel: Box::new(
                cx.listener(|page, (), window, cx| page.close_add_daemon_dialog(window, cx)),
            ),
            activation: Activation::Fields(vec![
                (
                    dest_focus,
                    Box::new(cx.listener(|page, (), window, cx| {
                        page.enter_add_daemon_destination(window, cx);
                    })),
                ),
                (
                    name_focus,
                    Box::new(cx.listener(|page, (), window, cx| {
                        if page
                            .add_daemon
                            .as_ref()
                            .is_some_and(AddDaemonState::can_submit)
                        {
                            page.submit_add_daemon(window, cx);
                        }
                    })),
                ),
            ]),
            width: ADD_DIALOG_WIDTH,
            body,
            on_scrim: Some(Box::new(move |_, window, cx| {
                drop(page_scrim.update(cx, |page, cx| page.close_add_daemon_dialog(window, cx)));
            })),
        })
    }

    pub(super) fn render_remove_daemon_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Dialog> {
        let (name, focus, focus_pending) = {
            let confirm = self.remove_confirm.as_mut()?;
            let pending = confirm.focus_pending;
            confirm.focus_pending = false;
            (confirm.name.clone(), confirm.focus.clone(), pending)
        };
        if focus_pending {
            window.focus(&focus, cx);
        }
        let page_scrim = cx.weak_entity();
        let body = div()
            .flex()
            .flex_col()
            .gap(unit(16.))
            .track_focus(&focus)
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(unit(6.))
                    .child(
                        div()
                            .text_size(unit(18.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(colors::TEXT.to_hsla())
                            .child(format!("Remove {name}?")),
                    )
                    .child(
                        div()
                            .text_size(unit(13.))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child("This disconnects this Client and removes the Daemon from your Client settings. Nothing is changed on the other Machine."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(unit(8.))
                    .child(
                        button("remove-daemon-cancel", Button::Quiet, true, window, cx)
                            .debug_selector(|| "remove-daemon-cancel".into())
                            .on_click(cx.listener(|page, _, _, cx| {
                                page.cancel_remove_daemon(cx);
                            }))
                            .child("Cancel"),
                    )
                    .child(
                        button("remove-daemon-confirm", Button::Primary, true, window, cx)
                            .debug_selector(|| "remove-daemon-confirm".into())
                            .on_click(cx.listener(|page, _, _, cx| {
                                page.confirm_remove_daemon(cx);
                            }))
                            .child("Remove"),
                    ),
            );
        Some(Dialog {
            kind: DialogKind::RemoveDaemon,
            cancel: Box::new(cx.listener(|page, (), _, cx| page.cancel_remove_daemon(cx))),
            activation: Activation::Buttons,
            width: REMOVE_DIALOG_WIDTH,
            body,
            on_scrim: Some(Box::new(move |_, _, cx| {
                drop(page_scrim.update(cx, SettingsPage::cancel_remove_daemon));
            })),
        })
    }
}

trait WhenEnabled: Sized {
    fn when_enabled(self, enabled: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if enabled { f(self) } else { self }
    }
}
impl<T> WhenEnabled for T {}

fn dialog_input_field(
    id: &'static str,
    label: &'static str,
    value: &str,
    placeholder: &'static str,
    focus: &FocusHandle,
    on_change: impl Fn(&str, &mut Window, &mut gpui::App) + 'static,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(unit(6.))
        .child(
            div()
                .text_size(unit(12.))
                .text_color(colors::TEXT_2.to_hsla())
                .child(label),
        )
        .child(text_field(
            div()
                .id(id)
                .debug_selector(move || id.into())
                .track_focus(focus)
                .h(unit(38.))
                .px(unit(12.))
                .rounded(unit(9.))
                .bg(colors::BG_INPUT.to_hsla())
                .border_1()
                .border_color(colors::BORDER.to_hsla())
                .flex()
                .items_center()
                .text_size(unit(13.))
                .text_color(colors::TEXT.to_hsla()),
            value,
            placeholder,
            focus,
            on_change,
        ))
}

fn render_probe_status(status: &ProbeStatus) -> Div {
    let (dot, text_color, text, slug) = match status {
        ProbeStatus::Idle => {
            return div()
                .debug_selector(|| "add-daemon-status-hint".into())
                .text_size(unit(12.))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child("Zaino tests the connection when you leave this field.");
        }
        ProbeStatus::Connecting => (
            colors::IDLE,
            colors::TEXT_MUTED,
            "Connecting…",
            "connecting",
        ),
        ProbeStatus::Found(msg) => (colors::SUCCESS, colors::TEXT_2, msg.as_str(), "found"),
        ProbeStatus::Error(msg) => (colors::DANGER, colors::DANGER, msg.as_str(), "error"),
    };
    let text = text.to_owned();
    div()
        .debug_selector(move || format!("add-daemon-status-{slug}"))
        .flex()
        .items_center()
        .gap(unit(8.))
        .text_size(unit(12.))
        .text_color(text_color.to_hsla())
        .child(
            div()
                .flex_none()
                .size(unit(6.))
                .rounded_full()
                .bg(dot.to_hsla()),
        )
        .child(div().flex_1().min_w(unit(0.)).child(text))
}
