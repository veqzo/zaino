use super::*;
use crate::ui::components::{Activation, Button, Dialog, DialogKind, button};

enum Action {
    Restart {
        target: gpui::WeakEntity<ZainoShell>,
        name: String,
    },
    Archive(String),
}

pub(super) struct StopDialog {
    action: Action,
    cancel: gpui::FocusHandle,
    focus_pending: bool,
}

impl ZainoShell {
    pub(super) fn request_restart(&mut self, cx: &mut Context<Self>) {
        if self.workspace_shell.model.active_session_count() == 0 {
            self.settings_page.update(cx, SettingsPage::restart_daemon);
            return;
        }
        let target = cx.weak_entity();
        let name = self.daemon_label.clone().unwrap_or_else(|| "Local".into());
        let host = daemons::connections_of(self, cx)
            .map_or_else(|| target.clone(), |group| group.read(cx).selected_shell());
        cx.defer(move |cx| {
            drop(host.update(cx, |shell, cx| {
                shell.confirm_stop(Action::Restart { target, name }, cx);
            }));
        });
    }

    pub(super) fn request_archive_session(&mut self, id: &str, cx: &mut Context<Self>) {
        use zaino_protocol::SessionStateKind::{NeedsYou, Running, WaitingForReply};
        if self
            .workspace_shell
            .model
            .session(id)
            .is_some_and(|session| matches!(session.state, Running | WaitingForReply | NeedsYou))
        {
            self.confirm_stop(Action::Archive(id.to_owned()), cx);
        } else {
            self.archive_session(id, cx);
        }
    }

    fn confirm_stop(&mut self, action: Action, cx: &mut Context<Self>) {
        self.stop_dialog = Some(StopDialog {
            action,
            cancel: cx.focus_handle().tab_stop(true),
            focus_pending: true,
        });
        cx.notify();
    }

    fn stop_confirmed(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.stop_dialog.take() else {
            return;
        };
        match request.action {
            Action::Archive(id) => self.archive_session(&id, cx),
            Action::Restart { target, .. } => cx.defer(move |cx| {
                if let Some(target) = target.upgrade() {
                    target
                        .read(cx)
                        .settings_page
                        .clone()
                        .update(cx, SettingsPage::restart_daemon);
                }
            }),
        }
        cx.notify();
    }

    fn cancel_stop(&mut self, cx: &mut Context<Self>) {
        self.stop_dialog = None;
        cx.notify();
    }

    pub(super) fn stop_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Dialog> {
        let request = self.stop_dialog.as_mut()?;
        let (kind, title, explanation, label, selector) = match &request.action {
            Action::Archive(_) => (
                DialogKind::Archive,
                "Archive session?".to_owned(),
                "This stops the active Session and cancels open permission requests. The Session history stays available.".to_owned(),
                "Archive",
                "archive-confirm",
            ),
            Action::Restart { target, name } => {
                let target = target.upgrade()?;
                let count = if target == cx.entity() {
                    self.workspace_shell.model.active_session_count()
                } else {
                    target.read(cx).workspace_shell.model.active_session_count()
                };
                let noun = if count == 1 { "Session" } else { "Sessions" };
                (
                    DialogKind::Restart,
                    format!("Restart {name}?"),
                    format!("This stops {count} active {noun}. Open permission requests are cancelled."),
                    "Restart",
                    "restart-confirm",
                )
            }
        };
        if std::mem::take(&mut request.focus_pending) {
            window.focus(&request.cancel, cx);
        }
        let host = cx.weak_entity();
        let body = div()
            .flex()
            .flex_col()
            .gap(unit(16.))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_size(unit(18.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(
                div()
                    .text_size(unit(13.))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child(explanation),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(unit(8.))
                    .child(
                        button("stop-cancel", Button::Quiet, true, window, cx)
                            .track_focus(&request.cancel)
                            .on_click(cx.listener(|shell, _, _, cx| shell.cancel_stop(cx)))
                            .child("Cancel"),
                    )
                    .child(
                        button(selector, Button::Primary, true, window, cx)
                            .debug_selector(move || selector.into())
                            .on_click(cx.listener(|shell, _, _, cx| shell.stop_confirmed(cx)))
                            .child(label),
                    ),
            );
        Some(Dialog {
            kind,
            cancel: Box::new(cx.listener(|shell, (), _, cx| shell.cancel_stop(cx))),
            activation: Activation::Buttons,
            width: 440.,
            body,
            on_scrim: Some(Box::new(move |_, _, cx| {
                drop(host.update(cx, ZainoShell::cancel_stop));
            })),
        })
    }
}
