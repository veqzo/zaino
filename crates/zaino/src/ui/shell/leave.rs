use super::*;
use crate::{
    theme::unit,
    ui::components::{Button, button},
};
type Continue = Box<dyn FnOnce(&mut gpui::App)>;
#[derive(Default)]
pub(super) struct Leave {
    visible: bool,
    pending: Option<Continue>,
    saving: bool,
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
        if !self.settings_page.update(cx, |page, cx| page.dirty(cx)) {
            return false;
        }
        self.leave.pending = Some(Box::new(action));
        cx.notify();
        true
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
            cx.defer(action);
        }
        cx.notify();
    }
    pub(super) fn leave_dialog(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        self.leave.pending.as_ref()?;
        let enabled = !self.settings_page.update(cx, |page, cx| page.saving(cx));
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .bg(gpui::black().opacity(0.55))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .p(unit(20.))
                        .rounded(unit(12.))
                        .bg(colors::BG_SELECTED.to_hsla())
                        .gap(unit(16.))
                        .child("Save settings before leaving?")
                        .child(
                            div()
                                .flex()
                                .gap(unit(8.))
                                .child(
                                    button("settings-stay", Button::Bordered, true, window, cx)
                                        .debug_selector(|| "settings-stay".into())
                                        .on_click(cx.listener(|shell, _, _, cx| {
                                            shell.leave.pending = None;
                                            shell.leave.saving = false;
                                            cx.notify();
                                        }))
                                        .child("Stay"),
                                )
                                .child(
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
                                    button(
                                        "settings-leave-save",
                                        Button::Primary,
                                        enabled,
                                        window,
                                        cx,
                                    )
                                    .debug_selector(|| "settings-leave-save".into())
                                    .on_click(cx.listener(|shell, _, _, cx| {
                                        shell.settings_page.update(cx, SettingsPage::save_all);
                                        shell.leave.saving = true;
                                        shell.finish_leave(cx);
                                    }))
                                    .child("Save settings"),
                                ),
                        ),
                ),
        )
    }
}
