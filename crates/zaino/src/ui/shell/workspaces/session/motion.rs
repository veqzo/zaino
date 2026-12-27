//! Retargetable animation state for the Session timeline (`DESIGN.md` §5.2).

use std::time::{Duration, Instant};

use crate::motion::Tween;

/// New message rise (`DESIGN.md` §5.2).
pub(super) const MESSAGE_RISE_DURATION: Duration = Duration::from_millis(180);
/// Tool output open and close (`DESIGN.md` §5.2).
pub(super) const TOOL_OUTPUT_DURATION: Duration = Duration::from_millis(180);

fn advance(
    tween: &mut Tween,
    target: f32,
    now: Instant,
    reduce: bool,
    duration: Duration,
) -> (f32, bool) {
    if reduce {
        *tween = Tween::settled(target, duration, false);
    }
    tween.retarget_at(target, now);
    let value = tween.value_at(now);
    (
        value,
        tween.active_at(now) && (value - target).abs() > f32::EPSILON,
    )
}

/// One-shot rise state for a new message row.
#[derive(Default)]
pub(super) struct RiseState {
    tween: Option<Tween>,
}

impl RiseState {
    /// Returns the rise progress (0 hidden, 1 settled) and whether it is still active.
    pub(super) fn progress(&mut self, fresh: bool, now: Instant, reduce: bool) -> (f32, bool) {
        let duration = MESSAGE_RISE_DURATION;
        let tween = self.tween.get_or_insert_with(|| {
            let start = if fresh && !reduce { 0.0 } else { 1.0 };
            Tween::settled(start, duration, false)
        });
        advance(tween, 1.0, now, reduce, duration)
    }
}

/// Retargetable open/close progress for collapsing content.
#[derive(Default)]
pub(super) struct CollapseState {
    tween: Option<Tween>,
}

impl CollapseState {
    /// Returns the open progress (0 closed, 1 open) and whether it is still active.
    pub(super) fn value(
        &mut self,
        open: bool,
        now: Instant,
        reduce: bool,
        duration: Duration,
    ) -> (f32, bool) {
        let target = f32::from(open);
        let tween = self
            .tween
            .get_or_insert_with(|| Tween::settled(target, duration, false));
        advance(tween, target, now, reduce, duration)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{CollapseState, MESSAGE_RISE_DURATION, RiseState, TOOL_OUTPUT_DURATION};

    #[test]
    fn timeline_motion_durations_match_the_design_table() {
        assert_eq!(MESSAGE_RISE_DURATION, Duration::from_millis(180));
        assert!(TOOL_OUTPUT_DURATION >= Duration::from_millis(180));
        assert!(TOOL_OUTPUT_DURATION <= Duration::from_millis(200));
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn collapse_starts_from_the_current_value_when_it_reverses() {
        let t0 = Instant::now();
        let duration = TOOL_OUTPUT_DURATION;
        let mut collapse = CollapseState::default();
        assert_eq!(collapse.value(false, t0, false, duration), (0.0, false));
        let (_, active) = collapse.value(true, t0, false, duration);
        assert!(active);
        let mid_time = t0 + Duration::from_millis(30);
        let (mid, active) = collapse.value(true, mid_time, false, duration);
        assert!(active);
        assert!(mid > 0.0 && mid < 1.0);
        let (reversed, active) = collapse.value(false, mid_time, false, duration);
        assert_eq!(reversed, mid);
        assert!(active);
        assert_eq!(
            collapse.value(false, mid_time + duration, false, duration),
            (0.0, false)
        );
        assert_eq!(
            collapse.value(false, mid_time + duration, true, duration),
            (0.0, false)
        );
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn rise_stays_settled_for_replay_scrolling_and_reduce_motion() {
        let t0 = Instant::now();
        let mut replay = RiseState::default();
        assert_eq!(replay.progress(false, t0, false), (1.0, false));
        let mut reduced = RiseState::default();
        assert_eq!(reduced.progress(true, t0, true), (1.0, false));
        let mut live = RiseState::default();
        assert_eq!(live.progress(true, t0, false).0, 0.0);
        let half = t0 + Duration::from_millis(90);
        let (value, active) = live.progress(false, half, false);
        assert!(active && value > 0.0 && value < 1.0);
        assert_eq!(
            live.progress(false, t0 + MESSAGE_RISE_DURATION, false),
            (1.0, false)
        );
    }
}
