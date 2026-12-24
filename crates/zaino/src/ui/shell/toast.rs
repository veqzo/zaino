//! The one toast slot of the main panel.
use super::*;
use crate::ui::components::Toast;
use gpui::{IntoElement as _, ParentElement as _, Render, WeakEntity};

pub(super) struct ToastView {
    owner: WeakEntity<ZainoShell>,
}

impl ToastView {
    pub(super) fn new(owner: WeakEntity<ZainoShell>) -> Self {
        Self { owner }
    }
}

impl Render for ToastView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let toast = self.owner.update(cx, super::ZainoShell::render_toast);
        let toast = toast.ok().flatten();
        div().relative().size_full().children(toast)
    }
}

impl ZainoShell {
    pub(super) fn notify_toast(&self, cx: &mut Context<Self>) {
        gpui::App::notify(cx, self.toast_view.entity_id());
    }

    pub(super) fn render_toast(&mut self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let toast = self.ui_toast.as_ref()?;
        crate::ui::count_render!(crate::ui::redraw_budget::View::Toast);
        let color = if toast.is_error {
            colors::DANGER
        } else {
            colors::TEXT
        };
        let toast = div()
            .text_color(color.to_hsla())
            .child(div().min_w(unit(0.)).flex_1().child(toast.text.clone()));
        let toast = self.suggestion_toast(toast, cx);
        Some(Toast(toast).into_any_element())
    }
}
