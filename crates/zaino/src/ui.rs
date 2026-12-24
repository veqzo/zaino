//! GPUI desktop UI for the Phase 1 Zaino Client (`DESIGN.md` §1–§8, §15.1).

pub(crate) mod components;
pub mod hold_delete;
pub(crate) mod orb;
pub(crate) mod progress_pill;
#[cfg(all(test, debug_assertions))]
pub(crate) mod redraw_budget;
mod scrollbar;
pub(crate) mod segmented;
pub mod shell;
pub mod sidebar;
pub(crate) mod sync_row;
#[cfg(all(test, debug_assertions))]
pub(crate) mod test_frames;
pub(crate) mod text_input;
pub mod title_bar;
pub(crate) mod views;

pub mod agent_config;
pub mod pixel_bar;
pub(crate) mod pixel_wave;

pub use shell::ZainoShell;

/// Counts a view render in debug test builds; compiles to nothing elsewhere.
#[cfg(all(test, debug_assertions))]
macro_rules! count_render {
    ($view:expr) => {
        $crate::ui::redraw_budget::record_render($view)
    };
}
/// Counts a view render in debug test builds; compiles to nothing elsewhere.
#[cfg(not(all(test, debug_assertions)))]
macro_rules! count_render {
    ($view:expr) => {};
}
pub(crate) use count_render;

pub(crate) struct EditorFailure(pub(crate) String);

pub(crate) fn with_omitted_secrets(message: String, count: usize) -> String {
    if count == 0 {
        return message;
    }
    let label = if count == 1 { "secret" } else { "secrets" };
    format!("{message} ({count} {label} omitted)")
}

/// Use render order for traversal and the Client accent for keyboard focus.
pub(crate) trait KeyboardControl: gpui::InteractiveElement {
    fn keyboard_control(self) -> Self {
        use gpui::Styled as _;
        self.tab_index(0).focus_visible(|style| {
            style
                .opacity(1.0)
                .border(gpui::px(crate::theme::layout::FOCUS_RING_WIDTH))
                .border_color(crate::theme::colors::ACCENT.to_hsla())
        })
    }
}
impl KeyboardControl for gpui::Stateful<gpui::Div> {}
