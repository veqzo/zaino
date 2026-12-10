//! Isolated Regenerate pixel-bar animation entity (`DESIGN.md` §5.4 C, §12.5).

use std::time::{Duration, Instant};

use gpui::{Context, IntoElement, ParentElement as _, Render, Styled as _, Window, div, px};

use crate::motion::Tween;
use crate::motion::dither::DitherTone;
use crate::motion::pixel_bar::bar_cells;
use crate::theme::colors;

const COLS: usize = 24;
const ROWS: usize = 5;
const CELL: f32 = 4.0;
const GAP: f32 = 1.0;
const DURATION: Duration = Duration::from_millis(900);

/// One-shot Bayer pixel bar shown while Regenerate runs.
pub struct PixelBar {
    tween: Tween,
    reduce_motion: bool,
}

impl PixelBar {
    /// Creates a settled (empty) bar.
    pub fn new(reduce_motion: bool) -> Self {
        Self {
            tween: Tween::settled(0.0, DURATION, reduce_motion),
            reduce_motion,
        }
    }

    /// Starts the bar from zero. Under Reduce motion it jumps straight to the full state.
    pub fn start(&mut self, reduce_motion: bool, cx: &mut Context<Self>) {
        self.reduce_motion = reduce_motion;
        self.tween = Tween::settled(0.0, DURATION, reduce_motion);
        self.tween.retarget(1.0);
        cx.notify();
    }

    /// Resets the bar to its empty state.
    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.tween = Tween::settled(0.0, DURATION, self.reduce_motion);
        cx.notify();
    }
}

impl Render for PixelBar {
    #[expect(
        clippy::cast_precision_loss,
        reason = "fixed small pixel-bar cell counts fit exactly in f32"
    )]
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        if self.tween.active_at(now) {
            window.request_animation_frame();
        }
        let cells = bar_cells(self.tween.value_at(now), COLS, ROWS, self.reduce_motion);
        let width = CELL.mul_add(COLS as f32, GAP * (COLS.saturating_sub(1)) as f32);

        let mut rows = Vec::with_capacity(ROWS);
        for row in 0..ROWS {
            let mut row_div = div().flex().gap(px(GAP));
            for col in 0..COLS {
                let tone = cells
                    .iter()
                    .find(|cell| cell.col == col && cell.row == row)
                    .map(|cell| cell.tone);
                let color = match tone {
                    Some(DitherTone::Accent) => colors::ACCENT.to_hsla(),
                    Some(DitherTone::Success) => colors::SUCCESS.to_hsla(),
                    None => colors::TRACK.to_hsla(),
                };
                row_div = row_div.child(div().size(px(CELL)).rounded(px(1.0)).bg(color));
            }
            rows.push(row_div);
        }

        div()
            .w(px(width))
            .h(px(CELL.mul_add(
                ROWS as f32,
                GAP * (ROWS.saturating_sub(1)) as f32,
            )))
            .flex()
            .flex_col()
            .gap(px(GAP))
            .children(rows)
    }
}
