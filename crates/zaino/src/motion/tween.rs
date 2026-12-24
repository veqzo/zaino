//! Retargetable ease-out-quint tween with Reduce motion support (`DESIGN.md` §5.1, §6.1).

use std::time::{Duration, Instant};

/// Interruptible ease-out-quint tween between two `f32` values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tween {
    from: f32,
    to: f32,
    start: Option<Instant>,
    dur: Duration,
    reduce_motion: bool,
}

impl Tween {
    /// Creates a settled tween at `initial` with the given transition duration.
    pub fn settled(initial: f32, dur: Duration, reduce_motion: bool) -> Self {
        Self {
            from: initial,
            to: initial,
            start: None,
            dur,
            reduce_motion,
        }
    }

    /// Creates a settled tween on the supplied clock.
    pub fn settled_at(initial: f32, dur: Duration, reduce_motion: bool, now: Instant) -> Self {
        Self {
            start: Some(now),
            ..Self::settled(initial, dur, reduce_motion)
        }
    }

    /// Evaluates the current tween value at `now`.
    pub fn value_at(&self, now: Instant) -> f32 {
        if self.reduce_motion || self.dur.is_zero() {
            return self.to;
        }
        let Some(start) = self.start else {
            return self.to;
        };
        let elapsed = now.saturating_duration_since(start);
        let t = (elapsed.as_secs_f32() / self.dur.as_secs_f32()).clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - t).powi(5);
        self.from + (self.to - self.from) * eased
    }

    /// Returns `true` while the tween is still animating at `now`.
    pub fn active_at(&self, now: Instant) -> bool {
        if self.reduce_motion || self.dur.is_zero() || (self.to - self.from).abs() <= f32::EPSILON {
            return false;
        }
        self.start
            .is_some_and(|start| now.saturating_duration_since(start) < self.dur)
    }

    /// Applies a new Reduce motion preference immediately.
    ///
    /// Turning it on jumps this tween to its target and stops it from requesting frames.
    pub fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.reduce_motion = reduce_motion;
        if reduce_motion {
            self.from = self.to;
        }
    }

    /// Returns `true` when `target` is already this tween's target.
    #[must_use]
    pub(crate) fn is_target(&self, target: f32) -> bool {
        (target - self.to).abs() <= f32::EPSILON
    }

    /// Restarts the transition clock from the current value at `now`.
    ///
    /// The target stays unchanged. This keeps coupled tweens on one timeline.
    pub(crate) fn restart_at(&mut self, now: Instant) {
        self.from = self.value_at(now);
        self.start = Some(now);
    }

    /// Retargets the tween toward `to` starting from its current value at `now`.
    pub fn retarget_at(&mut self, to: f32, now: Instant) {
        if self.is_target(to) {
            return;
        }
        let current = self.value_at(now);
        self.from = current;
        self.to = to;
        self.start = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::Tween;

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn tween_follows_ease_out_quint_curve() {
        let t0 = Instant::now();
        let dur = Duration::from_millis(200);
        let mut tween = Tween::settled(0.0, dur, false);
        tween.retarget_at(100.0, t0);

        assert!(tween.active_at(t0));
        assert!((tween.value_at(t0) - 0.0).abs() < 1e-4);

        // At t = 0.5: 1 - (0.5)^5 = 1 - 0.03125 = 0.96875 -> 96.875
        let half = tween.value_at(t0 + Duration::from_millis(100));
        assert!((half - 96.875).abs() < 1e-3);
        assert!(tween.active_at(t0 + Duration::from_millis(100)));

        // At t >= 1.0: settled at 100.0 and no longer active.
        assert!(!tween.active_at(t0 + dur));
        assert!((tween.value_at(t0 + dur) - 100.0).abs() < 1e-4);
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn tween_retargets_from_mid_flight_value() {
        let t0 = Instant::now();
        let dur = Duration::from_millis(200);
        let mut tween = Tween::settled(0.0, dur, false);
        tween.retarget_at(100.0, t0);

        let mid = t0 + Duration::from_millis(100);
        let mid_val = tween.value_at(mid);
        tween.retarget_at(0.0, mid);

        assert!((tween.value_at(mid) - mid_val).abs() < 1e-4);
        assert!((tween.value_at(mid + dur) - 0.0).abs() < 1e-4);
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn settled_tween_on_a_supplied_clock_is_inactive_immediately() {
        let t0 = Instant::now();
        let tween = Tween::settled_at(4.0, Duration::from_millis(220), false, t0);
        assert!(!tween.active_at(t0));
        assert!((tween.value_at(t0) - 4.0).abs() < f32::EPSILON);
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn reduce_motion_jumps_to_target_and_never_activates() {
        let t0 = Instant::now();
        let dur = Duration::from_millis(220);
        let mut tween = Tween::settled(0.0, dur, true);
        tween.retarget_at(272.0, t0);

        assert!(!tween.active_at(t0));
        assert!((tween.value_at(t0) - 272.0).abs() < 1e-4);
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn enabling_reduce_motion_mid_flight_jumps_to_the_end_state() {
        let t0 = Instant::now();
        let dur = Duration::from_millis(220);
        let mut tween = Tween::settled(0.0, dur, false);
        tween.retarget_at(272.0, t0);

        assert!(tween.active_at(t0));
        tween.set_reduce_motion(true);

        assert!(!tween.active_at(t0));
        assert!((tween.value_at(t0) - 272.0).abs() < 1e-4);
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    fn disabling_reduce_motion_after_the_jump_stays_settled() {
        let t0 = Instant::now();
        let dur = Duration::from_millis(220);
        let mut tween = Tween::settled(0.0, dur, false);
        tween.retarget_at(272.0, t0);
        tween.set_reduce_motion(true);
        tween.set_reduce_motion(false);

        assert!(!tween.active_at(t0));
        assert!((tween.value_at(t0) - 272.0).abs() < 1e-4);
    }
}
