//! One-shot Pixel Wave overlay entity (`DESIGN.md` §5.4 A).
//!
//! The overlay is a transparent canvas on top of the main panel. It paints no hitboxes,
//! has no focus handle and no event listeners, so clicks, keys and focus pass through.

use std::time::{Duration, Instant};

use gpui::{
    Bounds, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
    Window, canvas, div, fill, point, px, size,
};

use crate::motion::dither::{DitherCell, DitherTone, lit_cells_scaled};
use crate::theme::{colors, layout};

/// Pixel Wave duration (`DESIGN.md` §5.4 A).
pub(crate) const DURATION: Duration = Duration::from_millis(1100);
/// Wave cell alpha (`DESIGN.md` §5.4 A).
const CELL_ALPHA: f32 = 0.55;

/// Converts the window rem size into the wave scale factor.
pub(crate) fn rem_scale(rem: f32) -> f32 {
    if rem.is_finite() && rem > 0.0 {
        f32::from(crate::theme::unit(1.).to_pixels(px(rem)))
    } else {
        1.0
    }
}

/// Returns whether a square lies fully inside the rounded panel corners.
///
/// Straight panel edges are clipped by the main panel's overflow mask; this keeps the
/// wave's corner cells inside the rounded border as well.
pub(crate) fn cell_inside_rounded_rect(
    cell: &DitherCell,
    width: f32,
    height: f32,
    radius: f32,
) -> bool {
    if cell.x < 0.0 || cell.y < 0.0 || cell.x >= width || cell.y >= height {
        return false;
    }
    let radius = radius.min(width / 2.0).min(height / 2.0);
    if radius <= 0.0 {
        return true;
    }
    let right = cell.x + cell.size;
    let bottom = cell.y + cell.size;

    let top_left = cell.x < radius
        && cell.y < radius
        && (radius - cell.x).powi(2) + (radius - cell.y).powi(2) > radius * radius;
    let top_right = right > width - radius
        && cell.y < radius
        && (right - (width - radius)).powi(2) + (radius - cell.y).powi(2) > radius * radius;
    let bottom_left = cell.x < radius
        && bottom > height - radius
        && (radius - cell.x).powi(2) + (bottom - (height - radius)).powi(2) > radius * radius;
    let bottom_right = right > width - radius
        && bottom > height - radius
        && (right - (width - radius)).powi(2) + (bottom - (height - radius)).powi(2)
            > radius * radius;

    !(top_left || top_right || bottom_left || bottom_right)
}

/// One-shot Pixel Wave overlay rendered over the main panel.
pub(crate) struct PixelWave {
    started: Option<Instant>,
    window_visible: bool,
    page_visible: bool,
    #[cfg(any(test, feature = "test-support"))]
    frozen: Option<f32>,
}

impl PixelWave {
    /// Creates an idle wave overlay.
    pub(crate) fn new() -> Self {
        Self {
            started: None,
            window_visible: true,
            page_visible: true,
            #[cfg(any(test, feature = "test-support"))]
            frozen: None,
        }
    }

    /// Starts one linear 1.1 s pass unless Reduce motion is on or the window is hidden.
    fn is_visible(&self) -> bool {
        self.window_visible && self.page_visible
    }

    pub(crate) fn overlay_active(&self) -> bool {
        if self.started.is_some() {
            return true;
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            self.frozen.is_some()
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            false
        }
    }

    pub(crate) fn start(&mut self, cx: &mut Context<Self>) {
        if cx.reduce_motion() || !self.is_visible() {
            self.started = None;
            return;
        }
        self.started = Some(cx.background_executor().now());
        #[cfg(any(test, feature = "test-support"))]
        {
            self.frozen = None;
        }
        cx.notify();
    }

    /// Tracks window visibility. Hiding the window stops an active pass and blocks new ones.
    pub(crate) fn set_window_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        let changed = self.window_visible != visible;
        self.window_visible = visible;
        if !visible && self.started.take().is_some() && changed {
            cx.notify();
        }
    }

    /// Tracks whether the Workspace page is visible. Leaving it stops an active pass.
    pub(crate) fn set_page_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        let changed = self.page_visible != visible;
        self.page_visible = visible;
        if !visible && self.started.take().is_some() && changed {
            cx.notify();
        }
    }

    /// Freezes the wave at normalized time `t` for deterministic headless screenshots.
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn show_at(&mut self, t: f32, cx: &mut Context<Self>) {
        self.started = None;
        self.frozen = Some(t);
        cx.notify();
    }

    /// Clears any active or frozen pass.
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        self.started = None;
        self.frozen = None;
        cx.notify();
    }

    fn progress(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<f32> {
        if cx.reduce_motion() || !window.is_visible() || !self.page_visible {
            if self.started.take().is_some() {
                cx.notify();
            }
            self.window_visible = window.is_visible();
            return None;
        }
        self.window_visible = true;
        #[cfg(any(test, feature = "test-support"))]
        if let Some(t) = self.frozen {
            return (0.0..1.0).contains(&t).then_some(t);
        }
        let started = self.started?;
        let elapsed = cx
            .background_executor()
            .now()
            .saturating_duration_since(started);
        if elapsed >= DURATION {
            self.started = None;
            return None;
        }
        let t = elapsed.as_secs_f32() / DURATION.as_secs_f32();
        (0.0..1.0).contains(&t).then_some(t)
    }
}

impl Render for PixelWave {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::PixelWave);
        let Some(t) = self.progress(window, cx) else {
            return div().into_any_element();
        };
        #[cfg(any(test, feature = "test-support"))]
        let animate = self.frozen.is_none();
        #[cfg(not(any(test, feature = "test-support")))]
        let animate = true;
        if animate {
            #[expect(
                clippy::disallowed_methods,
                reason = "the wave loops while a test runs. Only its own view renders, and it stops when hidden"
            )]
            window.request_animation_frame();
        }

        div()
            .debug_selector(|| "pixel-wave".into())
            .absolute()
            .inset_0()
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, _| {
                        let width = f32::from(bounds.size.width);
                        let height = f32::from(bounds.size.height);
                        let scale = rem_scale(f32::from(window.rem_size()));
                        let radius = layout::PANEL_RADIUS * scale;
                        for cell in lit_cells_scaled(t, width, height, false, scale) {
                            if !cell_inside_rounded_rect(&cell, width, height, radius) {
                                continue;
                            }
                            let origin = bounds.origin + point(px(cell.x), px(cell.y));
                            let bounds = Bounds::new(origin, size(px(cell.size), px(cell.size)));
                            let color = match cell.tone {
                                DitherTone::Accent => colors::ACCENT,
                                DitherTone::Success => colors::SUCCESS,
                            };
                            window.paint_quad(fill(bounds, color.to_hsla().opacity(CELL_ALPHA)));
                        }
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{cell_inside_rounded_rect, rem_scale};
    use crate::motion::dither::DitherTone;

    fn cell(x: f32, y: f32) -> crate::motion::dither::DitherCell {
        crate::motion::dither::DitherCell {
            x,
            y,
            size: 6.0,
            tone: DitherTone::Accent,
        }
    }

    #[test]
    fn rem_scale_matches_default_rem_and_falls_back() {
        assert!((rem_scale(16.0) - 1.0).abs() < f32::EPSILON);
        assert!((rem_scale(20.0) - 1.25).abs() < f32::EPSILON);
        assert!((rem_scale(0.0) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn rounded_corners_hide_corner_cells_and_keep_edge_cells() {
        let (width, height, radius) = (200.0, 120.0, 16.0);
        assert!(!cell_inside_rounded_rect(
            &cell(0.0, 0.0),
            width,
            height,
            radius
        ));
        assert!(!cell_inside_rounded_rect(
            &cell(width - 6.0, 0.0),
            width,
            height,
            radius
        ));
        assert!(!cell_inside_rounded_rect(
            &cell(0.0, height - 6.0),
            width,
            height,
            radius
        ));
        assert!(!cell_inside_rounded_rect(
            &cell(width - 6.0, height - 6.0),
            width,
            height,
            radius
        ));
        assert!(cell_inside_rounded_rect(
            &cell(16.0, 0.0),
            width,
            height,
            radius
        ));
        assert!(cell_inside_rounded_rect(
            &cell(0.0, 16.0),
            width,
            height,
            radius
        ));
        assert!(cell_inside_rounded_rect(
            &cell(width / 2.0, height / 2.0),
            width,
            height,
            radius
        ));
        assert!(!cell_inside_rounded_rect(
            &cell(width, 10.0),
            width,
            height,
            radius
        ));
    }
}
