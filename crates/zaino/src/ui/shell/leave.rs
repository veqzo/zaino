use super::*;
use crate::{
    theme::unit,
    ui::components::{Button, Dialog, button},
};
const UNSAVED_SETTINGS: &str =
    "You have unsaved changes. Save them before you leave Settings, or discard them.";
/// Stops the search when no control outside the page takes the focus.
const MAX_TAB_STOPS: usize = 1000;
type Continue = Box<dyn FnOnce(&mut gpui::App)>;
#[derive(Default, PartialEq, Eq)]
enum LeaveReason {
    #[default]
    Settings,
    DraftsOnly,
}

#[derive(Default)]
pub(super) struct Leave {
    visible: bool,
    reason: LeaveReason,
    drafts: usize,
    pending: Option<Continue>,
    saving: bool,
    focus: Option<gpui::FocusHandle>,
    focus_pending: bool,
}
impl ZainoShell {
    pub(super) fn render_settings(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let compact = self.drawer_open() && window.viewport_size().width / window.rem_size() < 75.;
        if self.settings_page.read(cx).compact != compact {
            self.settings_page.update(cx, |page, cx| {
                page.compact = compact;
                cx.notify();
            });
        }
        cached_page(self.settings_page.clone())
    }
    pub(super) fn ask_leave(
        &mut self,
        action: impl FnOnce(&mut gpui::App) + 'static,
        cx: &mut Context<Self>,
    ) -> bool {
        self.leave.pending.is_some() || self.ask_quit(0, action, cx)
    }

    /// Asks before the app closes. Replaces an open question about leaving Settings.
    pub(super) fn ask_quit(
        &mut self,
        drafts: usize,
        action: impl FnOnce(&mut gpui::App) + 'static,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.leave.saving {
            return true;
        }
        self.leave.reason = if self.settings_page.update(cx, |page, cx| page.dirty(cx)) {
            LeaveReason::Settings
        } else if drafts > 0 {
            LeaveReason::DraftsOnly
        } else {
            return false;
        };
        self.leave.drafts = drafts;
        if self.leave.focus.is_none() {
            self.leave.focus = Some(cx.focus_handle().tab_stop(true));
        }
        self.leave.pending = Some(Box::new(action));
        self.leave.focus_pending = true;
        cx.notify();
        true
    }
    fn cancel_leave(&mut self, cx: &mut Context<Self>) {
        self.leave.pending = None;
        self.leave.saving = false;
        self.leave.focus_pending = false;
        cx.notify();
    }
    /// Moves the focus between the controls of a dialog above the shell, and skips the page behind it.
    pub(super) fn focus_in_dialog(
        &self,
        step: fn(&mut Window, &mut gpui::App),
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        if self.hold_delete_dialog.is_some() {
            return;
        }
        let start = window.focused(cx);
        for _ in 0..MAX_TAB_STOPS {
            step(window, cx);
            if !self.root_focus.contains_focused(window, cx) {
                return;
            }
        }
        if let Some(start) = start {
            window.focus(&start, cx);
        }
    }

    pub(super) fn guard_route(&mut self, cx: &mut Context<Self>) {
        let route = self.state.route;
        if self.leave.visible && route != NavRoute::Settings {
            let shell = cx.weak_entity();
            if self.ask_leave(
                move |cx| {
                    if let Some(shell) = shell.upgrade() {
                        shell.update(cx, |shell, cx| {
                            shell.state.navigate(route);
                            cx.notify();
                        });
                    }
                },
                cx,
            ) {
                self.state.navigate(NavRoute::Settings);
            }
        }
        self.leave.visible = self.state.route == NavRoute::Settings;
    }
    pub(super) fn finish_leave(&mut self, cx: &mut Context<Self>) {
        if !self.leave.saving {
            return;
        }
        let (busy, dirty) = self
            .settings_page
            .update(cx, |page, cx| (page.saving(cx), page.dirty(cx)));
        if busy {
            return;
        }
        self.leave.saving = false;
        if let Some(action) = self.leave.pending.take()
            && !dirty
        {
            self.leave.visible = false;
            self.leave.focus_pending = false;
            cx.defer(action);
        }
        cx.notify();
    }
    pub(super) fn leave_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Dialog> {
        self.leave.pending.as_ref()?;
        let focus = self.leave.focus.clone()?;
        if self.leave.focus_pending {
            self.leave.focus_pending = false;
            window.focus(&focus, cx);
        }
        let enabled = !self.settings_page.update(cx, |page, cx| page.saving(cx));
        let shell_for_scrim = cx.weak_entity();
        let settings = self.leave.reason == LeaveReason::Settings;
        let warning = match self.leave.drafts {
            0 => None,
            1 => Some("1 message is not sent. It will be lost.".to_owned()),
            count => Some(format!("{count} messages are not sent. They will be lost.")),
        };
        let message = |text: String| {
            div()
                .text_size(unit(13.))
                .text_color(colors::TEXT_3.to_hsla())
                .child(text)
        };
        let body = div()
            .debug_selector(|| "settings-leave-dialog".into())
            .flex()
            .flex_col()
            .gap(unit(16.))
            .when(settings, |body| body.track_focus(&focus))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_key_down(cx.listener(|shell, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    shell.cancel_leave(cx);
                    cx.stop_propagation();
                }
            }))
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
                            .child(if settings {
                                "Save settings before leaving?"
                            } else {
                                "Quit Zaino?"
                            }),
                    )
                    .when(settings, |body| {
                        body.child(message(UNSAVED_SETTINGS.into()))
                    })
                    .children(warning.map(message)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(unit(8.))
                    .child(
                        button("settings-stay", Button::Quiet, true, window, cx)
                            .debug_selector(|| "settings-stay".into())
                            .on_click(cx.listener(|shell, _, _, cx| {
                                shell.cancel_leave(cx);
                            }))
                            .when(!settings, |button| button.track_focus(&focus))
                            .child(if settings { "Stay" } else { "Cancel" }),
                    )
                    .when(!settings, |row| {
                        row.child(
                            button("draft-quit", Button::Primary, true, window, cx)
                                .debug_selector(|| "draft-quit".into())
                                .on_click(cx.listener(|shell, _, _, cx| {
                                    if let Some(action) = shell.leave.pending.take() {
                                        cx.defer(action);
                                    }
                                }))
                                .child("Quit"),
                        )
                    })
                    .when(settings, |row| {
                        row.child(
                            button(
                                "settings-leave-discard",
                                Button::Bordered,
                                enabled,
                                window,
                                cx,
                            )
                            .debug_selector(|| "settings-leave-discard".into())
                            .on_click(cx.listener(|shell, _, _, cx| {
                                shell.settings_page.update(cx, SettingsPage::discard_all);
                                shell.leave.saving = true;
                                shell.finish_leave(cx);
                            }))
                            .child("Discard"),
                        )
                        .child(
                            button("settings-leave-save", Button::Primary, enabled, window, cx)
                                .debug_selector(|| "settings-leave-save".into())
                                .on_click(cx.listener(|shell, _, _, cx| {
                                    shell.settings_page.update(cx, SettingsPage::save_all);
                                    shell.leave.saving = true;
                                    shell.finish_leave(cx);
                                }))
                                .child("Save settings"),
                        )
                    }),
            );
        Some(Dialog {
            id: "settings-leave-dialog",
            width: 460.0,
            body,
            on_scrim: Some(Box::new(move |_, _, cx| {
                drop(shell_for_scrim.update(cx, ZainoShell::cancel_leave));
            })),
        })
    }
}
