//! Shared segment motion for segmented controls and the Effective category bar
//! (`DESIGN.md` §5.1, §5.2, §14.5).

use std::time::{Duration, Instant};

use gpui::{Div, Styled as _, div};

use crate::motion::Tween;
use crate::theme::{colors, unit};

/// Height of one segmented cell and its highlight.
pub(crate) const SEGMENT_HEIGHT: f32 = 28.0;
/// Corner radius of a segmented cell and its highlight.
pub(crate) const SEGMENT_RADIUS: f32 = 7.0;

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

/// Returns the span of `index` in `widths`.
#[must_use]
pub(crate) fn segment_span<const N: usize>(widths: &[f32; N], index: usize) -> SegmentSpan {
    let left = widths[..index].iter().sum();
    SegmentSpan {
        left,
        width: widths[index],
    }
}

/// Turns token counts into the width fractions of a stacked bar.
///
/// All fractions are zero when the total is zero.
#[must_use]
#[expect(
    clippy::cast_precision_loss,
    reason = "token counts are small enough for the bar animation"
)]
pub(crate) fn segment_fractions<const N: usize>(tokens: [usize; N]) -> [f32; N] {
    let total: usize = tokens.iter().sum();
    if total == 0 {
        return [0.0; N];
    }
    let total = total as f32;
    tokens.map(|count| count as f32 / total)
}

/// Renders the sliding highlight behind the cells of a segmented track.
#[must_use]
pub(crate) fn highlight_overlay(span: SegmentSpan) -> Div {
    div()
        .absolute()
        .left(unit(span.left))
        .top(unit(0.0))
        .w(unit(span.width))
        .h(unit(SEGMENT_HEIGHT))
        .rounded(unit(SEGMENT_RADIUS))
        .bg(colors::BG_SEGMENT.to_hsla())
}

/// Retargetable sliding highlight for one segmented control.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SlidingHighlight {
    left: Tween,
    width: Tween,
}

impl SlidingHighlight {
    /// Creates a settled highlight on `index` on the supplied animation clock.
    #[must_use]
    pub(crate) fn new_at<const N: usize>(
        widths: &[f32; N],
        index: usize,
        reduce_motion: bool,
        now: Instant,
    ) -> Self {
        let span = segment_span(widths, index);
        Self {
            left: Tween::settled_at(span.left, HIGHLIGHT_DURATION, reduce_motion, now),
            width: Tween::settled_at(span.width, HIGHLIGHT_DURATION, reduce_motion, now),
        }
    }

    /// Applies a new Reduce motion preference to both tween axes.
    pub(crate) fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.left.set_reduce_motion(reduce_motion);
        self.width.set_reduce_motion(reduce_motion);
    }

    /// Moves the highlight toward `index` from its current value at `now`.
    pub(crate) fn retarget_at<const N: usize>(
        &mut self,
        widths: &[f32; N],
        index: usize,
        now: Instant,
    ) {
        let span = segment_span(widths, index);
        self.left.retarget_at(span.left, now);
        self.width.retarget_at(span.width, now);
    }

    /// Returns `true` while either axis is still animating at `now`.
    #[must_use]
    pub(crate) fn active_at(&self, now: Instant) -> bool {
        self.left.active_at(now) || self.width.active_at(now)
    }

    /// Current highlight span at `now`.
    #[must_use]
    pub(crate) fn span_at(&self, now: Instant) -> SegmentSpan {
        SegmentSpan {
            left: self.left.value_at(now),
            width: self.width.value_at(now),
        }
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

    /// Moves every segment toward `targets` from its current value at `now`.
    ///
    /// When any target changes, every segment restarts on the shared `now` clock so the
    /// fractions keep one timeline and their sum stays constant.
    pub(crate) fn retarget_at(&mut self, targets: [f32; N], now: Instant) {
        if self
            .segments
            .iter()
            .zip(targets)
            .all(|(segment, target)| segment.is_target(target))
        {
            return;
        }
        for (segment, target) in self.segments.iter_mut().zip(targets) {
            segment.restart_at(now);
            segment.retarget_at(target, now);
        }
    }

    /// Returns `true` while any segment is still animating at `now`.
    #[must_use]
    pub(crate) fn active_at(&self, now: Instant) -> bool {
        self.segments.iter().any(|segment| segment.active_at(now))
    }

    /// Current segment values at `now`.
    #[must_use]
    pub(crate) fn values_at(&self, now: Instant) -> [f32; N] {
        self.segments.map(|segment| segment.value_at(now))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{SegmentSpan, SlidingHighlight, StackedBar, segment_fractions, segment_span};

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
    fn segment_span_accumulates_widths() {
        let widths = [80.0, 120.0];
        assert_span(segment_span(&widths, 0), 0.0, 80.0);
        assert_span(segment_span(&widths, 1), 80.0, 120.0);
    }

    #[test]
    fn segment_fractions_use_the_total_and_zero_for_an_empty_bar() {
        let fractions = segment_fractions([300, 100, 0, 0]);
        assert_close(fractions[0], 0.75);
        assert_close(fractions[1], 0.25);
        assert_close(fractions[2], 0.0);
        assert_close(fractions[3], 0.0);

        let empty = segment_fractions([0, 0, 0, 0]);
        assert_close(empty[0], 0.0);
        assert_close(empty[1], 0.0);
        assert_close(empty[2], 0.0);
        assert_close(empty[3], 0.0);
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn sliding_highlight_tweens_left_and_width_between_segments() {
        let t0 = Instant::now();
        let widths = [80.0, 120.0];
        let mut highlight = SlidingHighlight::new_at(&widths, 0, false, t0);
        highlight.retarget_at(&widths, 1, t0);

        assert!(highlight.active_at(t0));
        assert_span(highlight.span_at(t0), 0.0, 80.0);

        // At t = 0.5, ease-out quint is 1 - 0.5^5 = 0.96875.
        assert_span(highlight.span_at(t0 + HIGHLIGHT / 2), 77.5, 118.75);

        assert!(!highlight.active_at(t0 + HIGHLIGHT));
        assert_span(highlight.span_at(t0 + HIGHLIGHT), 80.0, 120.0);
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn sliding_highlight_reduce_motion_jumps_to_the_target() {
        let t0 = Instant::now();
        let widths = [80.0, 120.0];
        let mut highlight = SlidingHighlight::new_at(&widths, 0, true, t0);
        highlight.retarget_at(&widths, 1, t0);

        assert!(!highlight.active_at(t0));
        assert_span(highlight.span_at(t0), 80.0, 120.0);
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn sliding_highlight_reduce_motion_mid_flight_jumps_to_the_target() {
        let t0 = Instant::now();
        let widths = [80.0, 120.0];
        let mut highlight = SlidingHighlight::new_at(&widths, 0, false, t0);
        highlight.retarget_at(&widths, 1, t0);
        assert!(highlight.active_at(t0));

        highlight.set_reduce_motion(true);

        assert!(!highlight.active_at(t0));
        assert_span(highlight.span_at(t0), 80.0, 120.0);
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn stacked_bar_tweens_each_segment_and_shrinks_to_zero() {
        let t0 = Instant::now();
        let mut bar = StackedBar::<4>::new(false);
        bar.retarget_at([0.5, 0.0, 0.5, 0.0], t0);

        let start = bar.values_at(t0);
        assert_close(start[0], 0.0);
        assert_close(start[2], 0.0);

        let mid = bar.values_at(t0 + STACKED_BAR / 2);
        assert_close(mid[0], 0.484_375);
        assert_close(mid[1], 0.0);
        assert_close(mid[2], 0.484_375);

        assert!(!bar.active_at(t0 + STACKED_BAR));
        let end = bar.values_at(t0 + STACKED_BAR);
        assert_close(end[0], 0.5);
        assert_close(end[2], 0.5);

        bar.retarget_at([0.0; 4], t0 + STACKED_BAR);
        let shrink = bar.values_at(t0 + STACKED_BAR + STACKED_BAR / 2);
        assert_close(shrink[0], 0.015_625);
        assert_close(shrink[2], 0.015_625);
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn stacked_bar_mid_tween_retarget_keeps_one_timeline() {
        let t0 = Instant::now();
        let mut bar = StackedBar::<4>::new(false);
        bar.retarget_at([0.4, 0.3, 0.2, 0.1], t0);
        let settled = t0 + STACKED_BAR;
        assert_close(bar.values_at(settled).iter().sum(), 1.0);

        let first = settled + Duration::from_millis(10);
        bar.retarget_at([0.5, 0.3, 0.1, 0.1], first);
        let mid = first + STACKED_BAR / 2;
        assert_close(bar.values_at(mid).iter().sum(), 1.0);

        // The last segment keeps its 0.1 target, the others change.
        bar.retarget_at([0.2, 0.5, 0.2, 0.1], mid);
        for offset in [0, 40, 90, 170, 260] {
            let sum = bar
                .values_at(mid + Duration::from_millis(offset))
                .iter()
                .sum();
            assert_close(sum, 1.0);
        }
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn stacked_bar_reduce_motion_jumps_to_the_target() {
        let t0 = Instant::now();
        let mut bar = StackedBar::<4>::new(true);
        bar.retarget_at([0.1, 0.2, 0.3, 0.4], t0);

        assert!(!bar.active_at(t0));
        let values = bar.values_at(t0);
        assert_close(values[0], 0.1);
        assert_close(values[1], 0.2);
        assert_close(values[2], 0.3);
        assert_close(values[3], 0.4);
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn stacked_bar_reduce_motion_mid_flight_jumps_to_the_target() {
        let t0 = Instant::now();
        let mut bar = StackedBar::<4>::new(false);
        bar.retarget_at([0.1, 0.2, 0.3, 0.4], t0);
        assert!(bar.active_at(t0));

        bar.set_reduce_motion(true);

        assert!(!bar.active_at(t0));
        let values = bar.values_at(t0);
        assert_close(values[0], 0.1);
        assert_close(values[1], 0.2);
        assert_close(values[2], 0.3);
        assert_close(values[3], 0.4);
    }
}
