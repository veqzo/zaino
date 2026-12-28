use std::time::Instant;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, Window, div,
};

use super::ZainoShell;
use crate::theme::{colors, layout, unit};
use crate::ui::KeyboardControl as _;

/// Label shown while an automatic reconnect attempt is scheduled.
pub(super) const RETRY_PENDING_LABEL: &str = "Retry pending";

impl ZainoShell {
    pub(super) fn render_offline_page(
        &mut self,
        reason: String,
        retry_pending: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        now: Instant,
    ) -> gpui::Div {
        if let Some(draft) = self.offline_draft(window, cx, now) {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .child(div().flex_1().min_h(unit(0.)))
                .child(
                    div()
                        .debug_selector(|| "session-offline-notice".into())
                        .w_full()
                        .max_w(unit(660.0))
                        .px(unit(20.0))
                        .mb(unit(8.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(unit(12.0))
                        .child(
                            div()
                                .flex()
                                .min_w(unit(0.))
                                .items_center()
                                .gap(unit(8.0))
                                .child(
                                    div()
                                        .debug_selector(|| "session-offline-reason".into())
                                        .truncate()
                                        .text_size(unit(12.0))
                                        .text_color(colors::TEXT_3.to_hsla())
                                        .child(reason),
                                )
                                .when(retry_pending, |row| {
                                    row.child(retry_pending_label("offline-retry-pending"))
                                }),
                        )
                        .child(self.offline_reconnect_button(cx)),
                )
                .child(draft);
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(unit(12.0))
            .child(
                div()
                    .text_size(unit(18.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(colors::TEXT.to_hsla())
                    .child("Daemon offline"),
            )
            .child(
                div()
                    .max_w(unit(440.0))
                    .text_size(unit(13.0))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child(reason),
            )
            .when(retry_pending, |page| {
                page.child(retry_pending_label("offline-retry-pending"))
            })
            .child(self.offline_reconnect_button(cx))
    }

    fn offline_reconnect_button(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        div()
            .id("offline-reconnect-btn")
            .debug_selector(|| "offline-reconnect-btn".into())
            .flex_none()
            .track_focus(&self.retry_focus)
            .h(unit(30.0))
            .px(unit(14.0))
            .rounded(unit(layout::BUTTON_RADIUS))
            .bg(colors::PRIMARY_BG.to_hsla())
            .text_color(colors::PRIMARY_FG.to_hsla())
            .text_size(unit(12.0))
            .font_weight(gpui::FontWeight::MEDIUM)
            .border(unit(layout::FOCUS_RING_WIDTH))
            .border_color(colors::TRANSPARENT.to_hsla())
            .cursor_pointer()
            .hover(|style| style.bg(colors::PRIMARY_HOVER.to_hsla()))
            .keyboard_control()
            .on_click(cx.listener(|this, _, _, cx| this.retry_daemon(cx)))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .debug_selector(|| "offline-reconnect-label".into())
                    .child("Reconnect"),
            )
    }
}

pub(super) fn retry_pending_label(debug_selector: &'static str) -> gpui::Div {
    gpui::div()
        .debug_selector(move || debug_selector.into())
        .flex_none()
        .whitespace_nowrap()
        .text_size(unit(12.0))
        .text_color(colors::TEXT_3.to_hsla())
        .child(RETRY_PENDING_LABEL)
}
