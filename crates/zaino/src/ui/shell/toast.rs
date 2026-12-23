//! The one toast slot of the main panel.
use super::*;
use crate::ui::components::Toast;

impl ZainoShell {
    pub(super) fn render_toast(&mut self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let toast = self.ui_toast.as_ref()?;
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
