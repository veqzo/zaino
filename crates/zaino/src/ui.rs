//! GPUI desktop UI for the Phase 1 Zaino Client (`DESIGN.md` §1–§8, §15.1).

pub(crate) mod animation_slot;
pub(crate) mod components;
pub mod hold_delete;
pub(crate) mod layers;
pub(crate) mod markdown;
pub(crate) mod orb;
pub(crate) mod progress_pill;
#[cfg(all(test, debug_assertions))]
pub(crate) mod redraw_budget;
pub(crate) mod relative_clock;
mod row_selection;
mod scrollbar;
pub(crate) mod segmented;
pub(crate) mod selection;
pub mod shell;
pub mod sidebar;
pub(crate) mod sync_row;
#[cfg(all(test, debug_assertions))]
pub(crate) mod test_frames;
pub(crate) mod text_input;
pub mod title_bar;
pub(crate) mod trigger_pill;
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

/// Asks for one more frame of the current view, for motion that ends.
///
/// Call it only while the motion is active. An endless animation needs its own
/// view and its own reason at the call.
#[expect(
    clippy::disallowed_methods,
    reason = "motion that ends needs each frame until its end. The callers check that it is active"
)]
pub(crate) fn next_motion_frame(window: &gpui::Window) {
    window.request_animation_frame();
}

/// Tests redraw the whole window to check what a full frame draws.
#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    reason = "a test compares with a full redraw"
)]
pub(crate) fn full_redraw(window: &mut gpui::Window) {
    window.refresh();
}

pub(crate) struct EditorFailure(pub(crate) String);

pub(crate) fn with_omitted_secrets(message: String, count: usize) -> String {
    if count == 0 {
        return message;
    }
    let label = if count == 1 { "secret" } else { "secrets" };
    format!("{message} ({count} {label} omitted)")
}

/// Carries the focused keyboard control's bounds from prepaint to scroll areas.
///
/// GPUI reports focus changes after a frame is laid out. On the next keyboard frame the
/// focused control's focus-visible style tags its inherited text background, and its
/// hidden canvas reports the painted bounds. Each enclosing scroll area reads the bounds
/// and moves the scroll offset for the next frame until the control is in view.
mod focus_scroll {
    use std::cell::{Cell, RefCell};

    use gpui::{Bounds, Hsla, Pixels, SharedString};

    const SENTINEL_HUE: f32 = 0.123_456;

    thread_local! {
        static ACTIVE: Cell<bool> = const { Cell::new(false) };
        static BOUNDS: Cell<Option<Bounds<Pixels>>> = const { Cell::new(None) };
        static REQUESTED: Cell<bool> = const { Cell::new(false) };
        static STACK: RefCell<Vec<SharedString>> = const { RefCell::new(Vec::new()) };
        static OWNERS: RefCell<Vec<SharedString>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn begin_frame(active: bool) {
        ACTIVE.with(|value| value.set(active));
        BOUNDS.with(|bounds| bounds.set(None));
        STACK.with(|stack| stack.borrow_mut().clear());
        OWNERS.with(|owners| owners.borrow_mut().clear());
    }

    pub(super) fn active() -> bool {
        ACTIVE.with(Cell::get)
    }

    pub(super) fn push_scroll(name: SharedString) {
        STACK.with(|stack| stack.borrow_mut().push(name));
    }

    pub(super) fn pop_scroll() {
        STACK.with(|stack| {
            stack.borrow_mut().pop();
        });
    }

    pub(super) fn set_bounds(bounds: Bounds<Pixels>) {
        BOUNDS.with(|value| value.set(Some(bounds)));
        OWNERS.with(|owners| {
            *owners.borrow_mut() = STACK.with(|stack| stack.borrow().clone());
        });
    }

    pub(super) fn focused_bounds(name: &SharedString) -> Option<Bounds<Pixels>> {
        let owns = OWNERS.with(|owners| {
            owners
                .borrow()
                .iter()
                .any(|owner| owner.as_ref() == name.as_ref())
        });
        owns.then(|| BOUNDS.with(Cell::get)).flatten()
    }

    #[cfg(test)]
    pub(super) fn any_bounds() -> Option<Bounds<Pixels>> {
        BOUNDS.with(Cell::get)
    }

    #[cfg(test)]
    thread_local! {
        static CLIP: Cell<Option<Bounds<Pixels>>> = const { Cell::new(None) };
    }

    /// The area that the enclosing elements leave visible around the focused control.
    #[cfg(test)]
    pub(super) fn set_clip(clip: Bounds<Pixels>) {
        CLIP.with(|value| value.set(Some(clip)));
    }

    #[cfg(test)]
    pub(super) fn clip() -> Option<Bounds<Pixels>> {
        CLIP.with(Cell::get)
    }

    /// Lets the next render scroll the focused control into view.
    pub(super) fn request_scroll() {
        REQUESTED.with(|value| value.set(true));
    }

    pub(super) fn take_request() -> bool {
        REQUESTED.with(|value| value.replace(false))
    }

    pub(super) fn marker() -> Hsla {
        Hsla {
            h: SENTINEL_HUE,
            s: 0.0,
            l: 0.0,
            a: 0.0,
        }
    }

    pub(super) fn is_marker(style: &gpui::TextStyle) -> bool {
        style
            .background_color
            .is_some_and(|color| color.a == 0.0 && (color.h - SENTINEL_HUE).abs() < f32::EPSILON)
    }
}

/// Use render order for traversal and the Client accent for keyboard focus.
pub(crate) trait KeyboardControl {
    fn keyboard_control(self) -> Self;
}

impl KeyboardControl for gpui::Stateful<gpui::Div> {
    fn keyboard_control(self) -> Self {
        use gpui::{InteractiveElement as _, ParentElement as _, Styled as _};
        let marker = focus_scroll::marker();
        self.tab_index(0)
            .focus_visible(move |style| {
                style
                    .opacity(1.0)
                    .border(gpui::px(crate::theme::layout::FOCUS_RING_WIDTH))
                    .border_color(crate::theme::colors::ACCENT.to_hsla())
                    .text_bg(marker)
            })
            .child(
                gpui::div().absolute().inset_0().child(
                    gpui::canvas(
                        move |bounds, window, _| {
                            if focus_scroll::active()
                                && focus_scroll::is_marker(&window.text_style())
                            {
                                focus_scroll::set_bounds(bounds);
                                #[cfg(test)]
                                focus_scroll::set_clip(window.content_mask().bounds);
                                window.request_autoscroll(bounds);
                            }
                        },
                        |_, (), _, _| {},
                    )
                    .size_full(),
                ),
            )
    }
}
