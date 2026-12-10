//! Shared segment motion for segmented controls and the Effective category bar
//! (`DESIGN.md` §5.1, §5.2, §14.5).

use std::time::{Duration, Instant};

use gpui::{Div, Styled as _, div, px};

use crate::motion::Tween;
use crate::theme::colors;

const HIGHLIGHT_DURATION: Duration = Duration::from_millis(200);
const STACKED_BAR_DURATION: Duration = Duration::from_millis(260);

/// Horizontal span of one segment inside a segmented track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SegmentSpan {
    /// Left offset from the start of the track.
    pub left: f32,
    /// Segment width.
    pub width: f32,
}

/// Returns the span of `index` in `widths`, clamped to the last segment.
#[must_use]
pub(crate) fn segment_span(widths: &[f32], index: usize) -> SegmentSpan {
    if widths.is_empty() {
        return SegmentSpan {
            left: 0.0,
            width: 0.0,
        };
    }
    let index = index.min(widths.len() - 1);
    let left = widths[..index].iter().sum();
    SegmentSpan {
        left,
        width: widths[index],
    }
}

/// Renders the sliding highlight behind the cells of a segmented track.
#[must_use]
pub(crate) fn highlight_overlay(span: SegmentSpan, height: f32) -> Div {
    div()
        .absolute()
        .left(px(span.left))
        .top(px(0.0))
        .w(px(span.width))
        .h(px(height))
        .rounded(px(7.0))
        .bg(colors::BG_SEGMENT.to_hsla())
}

/// Retargetable sliding highlight for one segmented control.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SlidingHighlight {
    left: Tween,
    width: Tween,
}

impl SlidingHighlight {
    /// Creates a settled highlight on `index`.
    #[must_use]
    pub(crate) fn new(widths: &[f32], index: usize, reduce_motion: bool) -> Self {
        let span = segment_span(widths, index);
        Self {
            left: Tween::settled(span.left, HIGHLIGHT_DURATION, reduce_motion),
            width: Tween::settled(span.width, HIGHLIGHT_DURATION, reduce_motion),
        }
    }

    /// Applies a new Reduce motion preference to both tween axes.
    pub(crate) fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.left.set_reduce_motion(reduce_motion);
        self.width.set_reduce_motion(reduce_motion);
    }

    /// Moves the highlight toward `index` at `Instant::now()`.
    pub(crate) fn retarget(&mut self, widths: &[f32], index: usize) {
        self.retarget_at(widths, index, Instant::now());
    }

    /// Moves the highlight toward `index` from its current value at `now`.
    pub(crate) fn retarget_at(&mut self, widths: &[f32], index: usize, now: Instant) {
        let span = segment_span(widths, index);
        self.left.retarget_at(span.left, now);
        self.width.retarget_at(span.width, now);
    }

    /// Returns `true` while either axis is still animating at `now`.
    #[must_use]
    pub(crate) fn active_at(&self, now: Instant) -> bool {
        self.left.active_at(now) || self.width.active_at(now)
    }

    /// Returns `true` while either axis is still animating.
    #[must_use]
    pub(crate) fn active(&self) -> bool {
        self.active_at(Instant::now())
    }

    /// Current highlight span at `now`.
    #[must_use]
    pub(crate) fn span_at(&self, now: Instant) -> SegmentSpan {
        SegmentSpan {
            left: self.left.value_at(now),
            width: self.width.value_at(now),
        }
    }

    /// Current highlight span.
    #[must_use]
    pub(crate) fn span(&self) -> SegmentSpan {
        self.span_at(Instant::now())
    }
}

/// One retargetable [`Tween`] per segment of a stacked bar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct StackedBar<const N: usize> {
    segments: [Tween; N],
}

impl<const N: usize> StackedBar<N> {
    /// Creates a settled bar with every segment at zero.
    #[must_use]
    pub(crate) fn new(reduce_motion: bool) -> Self {
        Self {
            segments: [Tween::settled(0.0, STACKED_BAR_DURATION, reduce_motion); N],
        }
    }

    /// Applies a new Reduce motion preference to every segment.
    pub(crate) fn set_reduce_motion(&mut self, reduce_motion: bool) {
        for segment in &mut self.segments {
            segment.set_reduce_motion(reduce_motion);
        }
    }

    /// Moves every segment toward `targets` at `Instant::now()`.
    pub(crate) fn retarget(&mut self, targets: [f32; N]) {
        self.retarget_at(targets, Instant::now());
    }

    /// Moves every segment toward `targets` from its current value at `now`.
    pub(crate) fn retarget_at(&mut self, targets: [f32; N], now: Instant) {
        for (segment, target) in self.segments.iter_mut().zip(targets) {
            segment.retarget_at(target, now);
        }
    }

    /// Returns `true` while any segment is still animating at `now`.
    #[must_use]
    pub(crate) fn active_at(&self, now: Instant) -> bool {
        self.segments.iter().any(|segment| segment.active_at(now))
    }

    /// Returns `true` while any segment is still animating.
    #[must_use]
    pub(crate) fn active(&self) -> bool {
        self.active_at(Instant::now())
    }

    /// Current segment values at `now`.
    #[must_use]
    pub(crate) fn values_at(&self, now: Instant) -> [f32; N] {
        self.segments.map(|segment| segment.value_at(now))
    }

    /// Current segment values.
    #[must_use]
    pub(crate) fn values(&self) -> [f32; N] {
        self.values_at(Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{SegmentSpan, SlidingHighlight, StackedBar, segment_span};

    const HIGHLIGHT: Duration = Duration::from_millis(200);
    const STACKED_BAR: Duration = Duration::from_millis(260);

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-3,
            "expected {expected}, got {actual}"
        );
    }

    fn assert_span(actual: SegmentSpan, left: f32, width: f32) {
        assert_close(actual.left, left);
        assert_close(actual.width, width);
    }

    #[test]
    fn segment_span_accumulates_widths_and_clamps_the_index() {
        let widths = [80.0, 120.0];
        assert_span(segment_span(&widths, 0), 0.0, 80.0);
        assert_span(segment_span(&widths, 1), 80.0, 120.0);
        assert_span(segment_span(&widths, 9), 80.0, 120.0);
        assert_span(segment_span(&[], 0), 0.0, 0.0);
    }

    #[test]
    fn sliding_highlight_tweens_left_and_width_between_segments() {
        let t0 = Instant::now();
        let widths = [80.0, 120.0];
        let mut highlight = SlidingHighlight::new(&widths, 0, false);
        highlight.retarget_at(&widths, 1, t0);

        assert!(highlight.active_at(t0));
        assert_span(highlight.span_at(t0), 0.0, 80.0);

        // At t = 0.5, ease-out quint is 1 - 0.5^5 = 0.96875.
        assert_span(highlight.span_at(t0 + HIGHLIGHT / 2), 77.5, 118.75);

        assert!(!highlight.active_at(t0 + HIGHLIGHT));
        assert_span(highlight.span_at(t0 + HIGHLIGHT), 80.0, 120.0);
    }

    #[test]
    fn sliding_highlight_reduce_motion_jumps_to_the_target() {
        let t0 = Instant::now();
        let widths = [80.0, 120.0];
        let mut highlight = SlidingHighlight::new(&widths, 0, true);
        highlight.retarget_at(&widths, 1, t0);

        assert!(!highlight.active_at(t0));
        assert_span(highlight.span_at(t0), 80.0, 120.0);
    }

    #[test]
    fn stacked_bar_tweens_each_segment_and_shrinks_to_zero() {
        let t0 = Instant::now();
        let mut bar = StackedBar::<4>::new(false);
        bar.retarget_at([100.0, 0.0, 50.0, 0.0], t0);

        let start = bar.values_at(t0);
        assert_close(start[0], 0.0);
        assert_close(start[2], 0.0);

        let mid = bar.values_at(t0 + STACKED_BAR / 2);
        assert_close(mid[0], 96.875);
        assert_close(mid[1], 0.0);
        assert_close(mid[2], 48.4375);

        assert!(!bar.active_at(t0 + STACKED_BAR));
        let end = bar.values_at(t0 + STACKED_BAR);
        assert_close(end[0], 100.0);
        assert_close(end[2], 50.0);

        bar.retarget_at([0.0; 4], t0 + STACKED_BAR);
        let shrink = bar.values_at(t0 + STACKED_BAR + STACKED_BAR / 2);
        assert_close(shrink[0], 3.125);
        assert_close(shrink[2], 1.5625);
    }

    #[test]
    fn stacked_bar_reduce_motion_jumps_to_the_target() {
        let t0 = Instant::now();
        let mut bar = StackedBar::<4>::new(true);
        bar.retarget_at([10.0, 20.0, 30.0, 40.0], t0);

        assert!(!bar.active_at(t0));
        let values = bar.values_at(t0);
        assert_close(values[0], 10.0);
        assert_close(values[1], 20.0);
        assert_close(values[2], 30.0);
        assert_close(values[3], 40.0);
    }
}
