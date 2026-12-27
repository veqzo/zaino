use super::*;
use crate::ui::components::{Button, Dialog, button};

pub(super) struct Restart {
    target: gpui::WeakEntity<ZainoShell>,
    name: String,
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
                shell.restart = Some(Restart {
                    target,
                    name,
                    cancel: cx.focus_handle().tab_stop(true),
                    focus_pending: true,
                });
                cx.notify();
            }));
        });
    }

    fn cancel_restart(&mut self, cx: &mut Context<Self>) {
        self.restart = None;
        cx.notify();
    }

    pub(super) fn restart_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Dialog> {
        let request = self.restart.as_mut()?;
        let target = request.target.upgrade()?;
        let count = if target == cx.entity() {
            self.workspace_shell.model.active_session_count()
        } else {
            target.read(cx).workspace_shell.model.active_session_count()
        };
        let noun = if count == 1 { "Session" } else { "Sessions" };
        if std::mem::take(&mut request.focus_pending) {
            window.focus(&request.cancel, cx);
        }
        let host = cx.weak_entity();
        let body = div()
            .flex()
            .flex_col()
            .gap(unit(16.))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|shell, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    shell.cancel_restart(cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .text_size(unit(18.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(format!("Restart {}?", request.name)),
            )
            .child(
                div()
                    .text_size(unit(13.))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child(format!(
                        "This stops {count} active {noun}. Open permission requests are cancelled."
                    )),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(unit(8.))
                    .child(
                        button("restart-cancel", Button::Quiet, true, window, cx)
                            .track_focus(&request.cancel)
                            .on_click(cx.listener(|shell, _, _, cx| shell.cancel_restart(cx)))
                            .child("Cancel"),
                    )
                    .child(
                        button("restart-confirm", Button::Primary, true, window, cx)
                            .debug_selector(|| "restart-confirm".into())
                            .on_click(cx.listener(|shell, _, _, cx| {
                                if let Some(request) = shell.restart.take() {
                                    cx.defer(move |cx| {
                                        if let Some(target) = request.target.upgrade() {
                                            target
                                                .read(cx)
                                                .settings_page
                                                .clone()
                                                .update(cx, SettingsPage::restart_daemon);
                                        }
                                    });
                                    cx.notify();
                                }
                            }))
                            .child("Restart"),
                    ),
            );
        Some(Dialog {
            id: "restart-dialog",
            width: 440.,
            body,
            on_scrim: Some(Box::new(move |_, _, cx| {
                drop(host.update(cx, ZainoShell::cancel_restart));
            })),
        })
    }
}
