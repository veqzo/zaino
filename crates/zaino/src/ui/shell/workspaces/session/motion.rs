//! Retargetable animation state for the Session timeline (`DESIGN.md` §5.2).

use std::time::{Duration, Instant};

use gpui::Rgba;

use crate::motion::Tween;
use crate::theme::ColorToken;

/// New message rise (`DESIGN.md` §5.2).
pub(super) const MESSAGE_RISE_DURATION: Duration = Duration::from_millis(180);
/// Tool output open and close (`DESIGN.md` §5.2).
pub(super) const TOOL_OUTPUT_DURATION: Duration = Duration::from_millis(180);
/// Permission button row collapse (`DESIGN.md` §5.2).
pub(super) const PERMISSION_BUTTONS_DURATION: Duration = Duration::from_millis(200);
/// Permission card border colour change (`DESIGN.md` §5.2).
pub(super) const PERMISSION_BORDER_DURATION: Duration = Duration::from_millis(200);
/// Plan segment colour change (`DESIGN.md` §5.2).
pub(super) const PLAN_COLOR_DURATION: Duration = Duration::from_millis(350);
/// Sub-agent deck fan (`DESIGN.md` §5.2).
pub(super) const DECK_FAN_DURATION: Duration = Duration::from_millis(260);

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

/// Interruptible colour transition between two theme tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ColorTransition {
    from: Rgba,
    to: ColorToken,
    tween: Tween,
}

impl ColorTransition {
    /// A transition settled on `token`.
    pub(super) fn settled(token: ColorToken, duration: Duration) -> Self {
        Self {
            from: token.to_rgba(),
            to: token,
            tween: Tween::settled(1.0, duration, false),
        }
    }

    /// Current colour at `now`.
    pub(super) fn color_at(&self, now: Instant) -> Rgba {
        let progress = self.tween.value_at(now);
        if progress >= 1.0 {
            return self.to.to_rgba();
        }
        if progress <= 0.0 {
            return self.from;
        }
        let from = self.from;
        let to = self.to.to_rgba();
        Rgba {
            r: from.r + (to.r - from.r) * progress,
            g: from.g + (to.g - from.g) * progress,
            b: from.b + (to.b - from.b) * progress,
            a: from.a + (to.a - from.a) * progress,
        }
    }

    /// Retargets toward `target` from the current colour at `now`.
    ///
    /// Returns whether the transition still needs frames.
    pub(super) fn retarget_at(
        &mut self,
        target: ColorToken,
        now: Instant,
        reduce: bool,
        duration: Duration,
    ) -> bool {
        if reduce {
            *self = Self::settled(target, duration);
            return false;
        }
        if self.to != target {
            self.from = self.color_at(now);
            self.to = target;
            self.tween = Tween::settled(0.0, duration, false);
            self.tween.retarget_at(1.0, now);
        }
        self.tween.active_at(now) && self.tween.value_at(now) < 1.0
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        CollapseState, ColorTransition, DECK_FAN_DURATION, MESSAGE_RISE_DURATION,
        PERMISSION_BUTTONS_DURATION, PLAN_COLOR_DURATION, RiseState, TOOL_OUTPUT_DURATION,
    };
    use crate::theme::colors;

    #[test]
    fn timeline_motion_durations_match_the_design_table() {
        assert_eq!(MESSAGE_RISE_DURATION, Duration::from_millis(180));
        assert!(TOOL_OUTPUT_DURATION >= Duration::from_millis(180));
        assert!(TOOL_OUTPUT_DURATION <= Duration::from_millis(200));
        assert!(PERMISSION_BUTTONS_DURATION >= Duration::from_millis(180));
        assert!(PERMISSION_BUTTONS_DURATION <= Duration::from_millis(200));
        assert!(PLAN_COLOR_DURATION >= Duration::from_millis(300));
        assert!(PLAN_COLOR_DURATION <= Duration::from_millis(400));
        assert_eq!(DECK_FAN_DURATION, Duration::from_millis(260));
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

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn color_transition_interpolates_retargets_and_honors_reduce_motion() {
        let t0 = Instant::now();
        let mut transition = ColorTransition::settled(colors::SUCCESS, PLAN_COLOR_DURATION);
        let start = colors::SUCCESS.to_rgba();
        assert_eq!(transition.color_at(t0), start);
        let end = colors::ACCENT.to_rgba();
        assert!(transition.retarget_at(colors::ACCENT, t0, false, PLAN_COLOR_DURATION));
        let mid_time = t0 + Duration::from_millis(30);
        let mid = transition.color_at(mid_time);
        assert_ne!(mid, start);
        assert_ne!(mid, end);

        let other = colors::TRACK_TICK.to_rgba();
        assert!(transition.retarget_at(colors::TRACK_TICK, mid_time, false, PLAN_COLOR_DURATION));
        assert_eq!(
            transition.color_at(mid_time),
            mid,
            "retarget starts from current colour"
        );
        assert_eq!(transition.color_at(mid_time + PLAN_COLOR_DURATION), other);
        assert!(!transition.retarget_at(
            colors::TRACK_TICK,
            mid_time + PLAN_COLOR_DURATION,
            false,
            PLAN_COLOR_DURATION
        ));

        let current = transition.color_at(mid_time);
        assert!(!transition.retarget_at(colors::SUCCESS, mid_time, true, PLAN_COLOR_DURATION));
        assert_eq!(transition.color_at(mid_time), colors::SUCCESS.to_rgba());
        assert_ne!(current, colors::SUCCESS.to_rgba());
    }
}
