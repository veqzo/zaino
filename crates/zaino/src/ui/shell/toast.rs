//! The one toast slot of the main panel.
use std::time::Duration;

use gpui::{Context, IntoElement, ParentElement as _, Render, Styled as _, Window, div};
use zaino_protocol::escape_terminal_text;

use crate::theme::{colors, unit};
use crate::ui::components::Toast;

const TOAST_DURATION: Duration = Duration::from_millis(2200);

struct Shown {
    text: String,
    is_error: bool,
}

pub(super) struct ToastView {
    shown: Option<Shown>,
    sequence: u64,
}

impl ToastView {
    pub(super) fn new() -> Self {
        Self {
            shown: None,
            sequence: 0,
        }
    }

    /// Replaces the toast and returns its sequence number.
    pub(super) fn show(&mut self, text: &str, is_error: bool, cx: &mut Context<Self>) -> u64 {
        self.sequence = self.sequence.wrapping_add(1);
        let sequence = self.sequence;
        self.shown = Some(Shown {
            // Toasts can contain Workspace names, paths and errors; escape them all at the slot.
            text: escape_terminal_text(text),
            is_error,
        });
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOAST_DURATION).await;
            drop(this.update(cx, |view, cx| view.hide(sequence, cx)));
        })
        .detach();
        cx.notify();
        sequence
    }

    /// Removes the toast if it is still the one with `sequence`.
    pub(super) fn hide(&mut self, sequence: u64, cx: &mut Context<Self>) {
        if self.sequence == sequence && self.shown.take().is_some() {
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(super) fn text(&self) -> Option<&str> {
        self.shown.as_ref().map(|shown| shown.text.as_str())
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(super) fn clear(&mut self, cx: &mut Context<Self>) {
        self.shown = None;
        cx.notify();
    }
}

impl Render for ToastView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let toast = self.shown.as_ref().map(|shown| {
            crate::ui::count_render!(crate::ui::redraw_budget::View::Toast);
            let color = if shown.is_error {
                colors::DANGER
            } else {
                colors::TEXT
            };
            let toast = div()
                .text_color(color.to_hsla())
                .child(div().min_w(unit(0.)).flex_1().child(shown.text.clone()));
            Toast(toast)
        });
        div().relative().size_full().children(toast)
    }
}
