//! Triggers page motion timings and visible-only countdown timer (`DESIGN.md` §18.9).

use std::time::{Duration, Instant};

use gpui::{Context, Window};

use super::TriggersPage;

pub(super) const DETAILS_DURATION: Duration = Duration::from_millis(220);
pub(super) const ROW_FADE_DURATION: Duration = Duration::from_millis(120);
pub(super) const COUNTDOWN_INTERVAL: Duration = Duration::from_secs(60);

/// Returns an eased 0..=1 progress for an enter/reveal transition, jumping to 1.0 under Reduce motion.
pub(super) fn eased_progress(
    started: Option<Instant>,
    now: Instant,
    duration: Duration,
    animate: bool,
) -> (f32, bool) {
    if !animate {
        return (1.0, false);
    }
    let Some(start) = started else {
        return (1.0, false);
    };
    let elapsed = now.saturating_duration_since(start);
    if elapsed >= duration {
        return (1.0, false);
    }
    let t = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - t).powi(5);
    (eased, true)
}

/// Schedules a single 60 s countdown refresh timer while the page is rendered and has items (§18.9).
pub(super) fn ensure_countdown_timer(
    active: &mut bool,
    window: &Window,
    cx: &mut Context<TriggersPage>,
) {
    if *active || !window.is_visible() {
        return;
    }
    *active = true;
    let timer = cx.background_executor().timer(COUNTDOWN_INTERVAL);
    cx.spawn_in(window, async move |this, cx| {
        timer.await;
        drop(this.update(cx, |page, cx| {
            page.countdown_active = false;
            cx.notify();
        }));
    })
    .detach();
}

/// Returns whether transitions should animate in the current window.
pub(super) fn should_animate(window: &Window, cx: &Context<TriggersPage>) -> bool {
    !cx.reduce_motion() && window.is_window_active() && window.is_visible()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eased_progress_animates_and_honors_reduce_motion() {
        #[expect(
            clippy::disallowed_methods,
            reason = "Pure unit test without a GPUI TestAppContext"
        )]
        let start = Instant::now();
        let mid = start + Duration::from_millis(110);
        let end = start + DETAILS_DURATION;

        let (p_mid, active_mid) = eased_progress(Some(start), mid, DETAILS_DURATION, true);
        assert!(active_mid);
        assert!(p_mid > 0.0 && p_mid < 1.0);

        let (p_end, active_end) = eased_progress(Some(start), end, DETAILS_DURATION, true);
        assert!(!active_end);
        assert!((p_end - 1.0).abs() < f32::EPSILON);

        let (p_reduced, active_reduced) = eased_progress(Some(start), mid, DETAILS_DURATION, false);
        assert!(!active_reduced);
        assert!((p_reduced - 1.0).abs() < f32::EPSILON);
    }
}
