//! Isolated Regenerate pixel-bar animation entity (`DESIGN.md` §5.4 C, §12.5).

use gpui::{
    Bounds, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, Window, canvas, div, fill, point, px, size,
};

use crate::motion::Tween;
use crate::motion::pixel_bar::{BAR_COLS, BAR_DURATION, BAR_ROWS, bar_cells};
use crate::theme::{colors, unit};

const CELL: f32 = 4.0;
const GRID_STEP: f32 = 5.0;
pub(crate) const GRID_WIDTH: f32 = 400.0;
pub(crate) const GRID_HEIGHT: f32 = 20.0;

/// One-shot Bayer pixel bar shown while Regenerate runs.
pub struct PixelBar {
    tween: Tween,
    reduce_motion: bool,
    observers: Option<Vec<Subscription>>,
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    frozen: Option<f32>,
}

impl PixelBar {
    /// Creates a settled (empty) bar.
    pub fn new(reduce_motion: bool) -> Self {
        Self {
            tween: Tween::settled(0.0, BAR_DURATION, reduce_motion),
            reduce_motion,
            observers: None,
            #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
            frozen: None,
        }
    }

    pub fn set_reduce_motion(&mut self, reduce_motion: bool, cx: &mut Context<Self>) {
        if self.reduce_motion != reduce_motion {
            self.reduce_motion = reduce_motion;
            self.tween.set_reduce_motion(reduce_motion);
            cx.notify();
        }
    }

    fn ensure_observers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.observers.is_some() {
            return;
        }
        let visibility = cx.observe_window_visibility(window, |_, _, _, cx| cx.notify());
        self.observers = Some(vec![visibility]);
    }

    /// Starts the bar from zero, or continues from its current value when already running.
    /// Under Reduce motion it jumps straight to the full state.
    pub fn start(&mut self, reduce_motion: bool, cx: &mut Context<Self>) {
        self.reduce_motion = reduce_motion;
        self.tween.set_reduce_motion(reduce_motion);
        let now = cx.background_executor().now();
        if self.tween.active_at(now) {
            self.tween.restart_at(now);
        } else {
            self.tween = Tween::settled(0.0, BAR_DURATION, reduce_motion);
            self.tween.retarget_at(1.0, now);
        }
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        {
            self.frozen = None;
        }
        cx.notify();
    }

    /// Resets the bar to its empty state.
    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.tween = Tween::settled(0.0, BAR_DURATION, self.reduce_motion);
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        {
            self.frozen = None;
        }
        cx.notify();
    }

    /// Freezes the bar at a normalized progress for deterministic headless screenshots.
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn show_progress_for_screenshot(&mut self, progress: f32, cx: &mut Context<Self>) {
        self.frozen = Some(progress.clamp(0.0, 1.0));
        cx.notify();
    }
}

impl Render for PixelBar {
    #[expect(
        clippy::cast_precision_loss,
        reason = "fixed 80x4 bar grid indices fit exactly in f32"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::PixelBar);
        self.ensure_observers(window, cx);
        let now = cx.background_executor().now();
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        let (progress, animate) = match self.frozen {
            Some(progress) => (progress, false),
            None => (self.tween.value_at(now), self.tween.active_at(now)),
        };
        #[cfg(not(all(test, any(target_os = "linux", target_os = "macos"))))]
        let (progress, animate) = (self.tween.value_at(now), self.tween.active_at(now));
        if animate && window.is_visible() {
            crate::ui::next_motion_frame(window);
        }
        let cells = bar_cells(progress, BAR_COLS, BAR_ROWS, self.reduce_motion);
        let mut lit = [false; BAR_COLS * BAR_ROWS];
        for cell in cells {
            if let Some(index) = cell
                .row
                .checked_mul(BAR_COLS)
                .and_then(|row| row.checked_add(cell.col))
                && let Some(slot) = lit.get_mut(index)
            {
                *slot = true;
            }
        }
        let state_selector = if animate {
            "regenerate-bar-running"
        } else if progress >= 1.0 {
            "regenerate-bar-done"
        } else {
            "regenerate-bar"
        };
        let accent = colors::ACCENT.to_hsla();
        let track = colors::PIXEL_BAR_TRACK.to_hsla();

        div()
            .debug_selector(move || state_selector.into())
            .w(unit(GRID_WIDTH))
            .h(unit(GRID_HEIGHT))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, _| {
                        let scale = f32::from(bounds.size.width) / GRID_WIDTH;
                        let square = CELL * scale;
                        let step = GRID_STEP * scale;
                        for row in 0..BAR_ROWS {
                            for col in 0..BAR_COLS {
                                let is_lit = lit[row * BAR_COLS + col];
                                let origin = bounds.origin
                                    + point(px(col as f32 * step), px(row as f32 * step));
                                let cell = Bounds::new(origin, size(px(square), px(square)));
                                window.paint_quad(fill(cell, if is_lit { accent } else { track }));
                            }
                        }
                    },
                )
                .size_full(),
            )
    }
}
