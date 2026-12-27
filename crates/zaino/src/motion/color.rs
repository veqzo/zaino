//! Interruptible colour transitions for plan and ticket segments (`DESIGN.md` §5.2, §16.7).

use std::time::{Duration, Instant};

use gpui::Rgba;
use zaino_protocol::StepStatus;

use crate::motion::Tween;
use crate::theme::{ColorToken, colors};

/// Plan and ticket segment colour transition (`DESIGN.md` §5.2: 300–400ms).
pub const PLAN_SEGMENT_DURATION: Duration = Duration::from_millis(320);

/// Returns the theme colour token for a plan step status.
pub fn step_status_color(status: StepStatus) -> ColorToken {
    match status {
        StepStatus::Done => colors::SUCCESS,
        StepStatus::Current => colors::ACCENT,
        StepStatus::Rest => colors::TRACK,
    }
}

/// Interruptible colour transition between two theme tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorTransition {
    from: Rgba,
    to: ColorToken,
    tween: Tween,
}

impl ColorTransition {
    /// A transition settled on `token`.
    pub fn settled(token: ColorToken, duration: Duration) -> Self {
        Self {
            from: token.to_rgba(),
            to: token,
            tween: Tween::settled(1.0, duration, false),
        }
    }

    /// Current colour at `now`.
    pub fn color_at(&self, now: Instant) -> Rgba {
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
    pub fn retarget_at(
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

/// Retargetable colour transitions for a row of plan segments.
#[derive(Debug, Default)]
pub struct SegmentColorState {
    session: Option<String>,
    segments: Vec<ColorTransition>,
    active: bool,
}

impl SegmentColorState {
    /// Clears all segment transitions.
    pub fn clear(&mut self) {
        self.session = None;
        self.segments.clear();
        self.active = false;
    }

    /// Updates the segment targets for `session_id` at `now`.
    ///
    /// The first render for a session (or when the segment count changes) settles
    /// immediately without animating.
    pub fn prepare(
        &mut self,
        session_id: &str,
        statuses: &[StepStatus],
        animate: bool,
        now: Instant,
    ) {
        let same_session = self.session.as_deref() == Some(session_id);
        if !same_session || self.segments.len() != statuses.len() {
            self.session = Some(session_id.to_owned());
            self.segments = statuses
                .iter()
                .map(|&status| {
                    ColorTransition::settled(step_status_color(status), PLAN_SEGMENT_DURATION)
                })
                .collect();
            self.active = false;
            return;
        }
        let reduce = !animate;
        let mut any_active = false;
        for (transition, &status) in self.segments.iter_mut().zip(statuses) {
            any_active |= transition.retarget_at(
                step_status_color(status),
                now,
                reduce,
                PLAN_SEGMENT_DURATION,
            );
        }
        self.active = any_active;
    }

    /// Returns whether any segment transition still needs frames.
    pub fn active_at(&self, now: Instant) -> bool {
        self.active
            && self
                .segments
                .iter()
                .any(|t| t.tween.active_at(now) && t.tween.value_at(now) < 1.0)
    }

    /// Returns the rendered colour of segment `index` at `now`.
    pub fn color_at(&self, index: usize, status: StepStatus, now: Instant) -> Rgba {
        self.segments
            .get(index)
            .map_or_else(|| step_status_color(status).to_rgba(), |t| t.color_at(now))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use zaino_protocol::StepStatus;

    use super::{ColorTransition, PLAN_SEGMENT_DURATION, SegmentColorState, step_status_color};
    use crate::theme::colors;

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn color_transition_interpolates_retargets_and_honors_reduce_motion() {
        let t0 = Instant::now();
        let mut transition = ColorTransition::settled(colors::SUCCESS, PLAN_SEGMENT_DURATION);
        let start = colors::SUCCESS.to_rgba();
        assert_eq!(transition.color_at(t0), start);
        let end = colors::ACCENT.to_rgba();
        assert!(transition.retarget_at(colors::ACCENT, t0, false, PLAN_SEGMENT_DURATION));
        let mid_time = t0 + Duration::from_millis(80);
        let mid = transition.color_at(mid_time);
        assert_ne!(mid, start);
        assert_ne!(mid, end);

        let other = colors::TRACK.to_rgba();
        assert!(transition.retarget_at(colors::TRACK, mid_time, false, PLAN_SEGMENT_DURATION));
        assert_eq!(
            transition.color_at(mid_time),
            mid,
            "retarget starts from current colour"
        );
        assert_eq!(transition.color_at(mid_time + PLAN_SEGMENT_DURATION), other);
        assert!(!transition.retarget_at(
            colors::TRACK,
            mid_time + PLAN_SEGMENT_DURATION,
            false,
            PLAN_SEGMENT_DURATION
        ));

        assert!(!transition.retarget_at(colors::SUCCESS, mid_time, true, PLAN_SEGMENT_DURATION));
        assert_eq!(transition.color_at(mid_time), colors::SUCCESS.to_rgba());
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn segment_color_state_settles_first_render_animates_changes_and_respects_reduce_motion() {
        assert!(
            PLAN_SEGMENT_DURATION >= Duration::from_millis(300)
                && PLAN_SEGMENT_DURATION <= Duration::from_millis(400)
        );
        let t0 = Instant::now();
        let mut state = SegmentColorState::default();
        state.prepare("s1", &[StepStatus::Current, StepStatus::Rest], true, t0);
        assert!(
            !state.active_at(t0),
            "first render settles without animating"
        );
        assert_eq!(
            state.color_at(0, StepStatus::Current, t0),
            step_status_color(StepStatus::Current).to_rgba()
        );

        state.prepare("s1", &[StepStatus::Done, StepStatus::Current], true, t0);
        assert!(state.active_at(t0), "status change starts fading");
        let mid = t0 + Duration::from_millis(80);
        assert_ne!(
            state.color_at(0, StepStatus::Done, mid),
            step_status_color(StepStatus::Done).to_rgba()
        );
        assert_ne!(
            state.color_at(0, StepStatus::Done, mid),
            step_status_color(StepStatus::Current).to_rgba()
        );

        let end = t0 + PLAN_SEGMENT_DURATION;
        assert!(!state.active_at(end), "idle plan requests no frames");
        assert_eq!(
            state.color_at(0, StepStatus::Done, end),
            step_status_color(StepStatus::Done).to_rgba()
        );

        state.prepare("s1", &[StepStatus::Rest, StepStatus::Done], false, end);
        assert!(!state.active_at(end), "reduce motion jumps immediately");
        assert_eq!(
            state.color_at(0, StepStatus::Rest, end),
            step_status_color(StepStatus::Rest).to_rgba()
        );
    }
}
