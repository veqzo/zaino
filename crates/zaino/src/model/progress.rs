//! Pure Session Progress view model for the Step part (`DESIGN.md` §16.1, §16.3, §16.7).

use std::time::{Duration, Instant};

use zaino_protocol::{SessionProgress, SessionStateKind, SessionStep, StepStatus};

use crate::motion::Tween;
use crate::theme::{ColorToken, colors};

/// Maximum number of plan segments shown in the composer pill before one bar replaces them.
pub(crate) const MAX_PLAN_SEGMENTS: usize = 12;

/// Crossfade duration for Step text changes (`DESIGN.md` §16.7).
pub(crate) const STEP_TEXT_FADE: Duration = Duration::from_millis(160);

/// Step part of the composer pill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProgressView {
    /// The Daemon reported a current Step in the main plan.
    Step(StepView),
    /// No Step: show the Session state.
    State(SessionStateView),
}

/// Step position, plan segments, and text from the Daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StepView {
    /// One-based position of the Step in the plan.
    pub(crate) position: usize,
    /// Number of entries in the plan.
    pub(crate) count: usize,
    /// Text of the current Step.
    pub(crate) text: String,
    /// Plan segments, or one bar for plans with more than 12 entries.
    pub(crate) segments: PlanSegments,
}

/// Plan segment layout in the composer pill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PlanSegments {
    /// One segment per entry, in plan order.
    Segmented(Vec<StepStatus>),
    /// One bar replaces the segments when the plan has more than 12 entries.
    Bar {
        /// Number of completed entries.
        done: usize,
        /// Number of entries in the plan.
        total: usize,
    },
}

/// Session state shown when there is no Step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SessionStateView {
    /// Daemon-reported Session state.
    pub(crate) state: SessionStateKind,
    /// Label shown in the pill.
    pub(crate) label: &'static str,
    /// Status dot colour.
    pub(crate) color: ColorToken,
}

impl ProgressView {
    /// Turns the Daemon's Session Progress into the Step part of the composer pill.
    pub(crate) fn from_session(
        progress: Option<&SessionProgress>,
        state: SessionStateKind,
    ) -> Self {
        match progress.and_then(|progress| progress.step.as_ref()) {
            Some(step) => Self::Step(StepView::from_step(step)),
            None => Self::State(SessionStateView::from_state(state)),
        }
    }

    /// Returns the Step text when the Session has a Step.
    pub(crate) fn step_text(&self) -> Option<&str> {
        match self {
            Self::Step(step) => Some(&step.text),
            Self::State(_) => None,
        }
    }
}

impl StepView {
    fn from_step(step: &SessionStep) -> Self {
        let segments = if step.entries.len() > MAX_PLAN_SEGMENTS {
            PlanSegments::Bar {
                done: step
                    .entries
                    .iter()
                    .filter(|entry| entry.status == StepStatus::Done)
                    .count(),
                total: step.entries.len(),
            }
        } else {
            PlanSegments::Segmented(step.entries.iter().map(|entry| entry.status).collect())
        };
        Self {
            position: step.position,
            count: step.count,
            text: step.text.clone(),
            segments,
        }
    }
}

impl SessionStateView {
    fn from_state(state: SessionStateKind) -> Self {
        let (label, color) = match state {
            SessionStateKind::NeedsYou => ("Needs you", colors::ACCENT),
            SessionStateKind::Running => ("Running", colors::SUCCESS),
            SessionStateKind::WaitingForReply => ("Waiting for reply", colors::INFO),
            SessionStateKind::Error => ("Error", colors::DANGER),
            SessionStateKind::Idle => ("Idle", colors::IDLE),
        };
        Self {
            state,
            label,
            color,
        }
    }
}

/// Crossfade state for Step text changes (`DESIGN.md` §16.7).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StepTextFade {
    reduce_motion: bool,
    shown: Option<String>,
    previous: Option<String>,
    tween: Tween,
}

impl StepTextFade {
    /// Creates a settled crossfade with no shown text.
    pub(crate) fn new(reduce_motion: bool) -> Self {
        Self {
            reduce_motion,
            shown: None,
            previous: None,
            tween: Tween::settled(1.0, Duration::ZERO, reduce_motion),
        }
    }

    /// Applies a new Reduce motion preference immediately.
    pub(crate) fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.reduce_motion = reduce_motion;
        self.tween.set_reduce_motion(reduce_motion);
    }

    /// Updates the target Step text at `now`, starting a crossfade when both texts exist.
    pub(crate) fn update(&mut self, text: Option<&str>, now: Instant) {
        let next = text.map(str::to_owned);
        if self.shown == next {
            return;
        }
        let crossfade = self.shown.is_some() && next.is_some();
        let start = if crossfade && self.tween.active_at(now) {
            self.tween.value_at(now)
        } else {
            0.0
        };
        self.previous = if crossfade { self.shown.clone() } else { None };
        self.shown = next;
        if crossfade {
            self.tween = Tween::settled(start, STEP_TEXT_FADE, self.reduce_motion);
            self.tween.retarget_at(1.0, now);
        } else {
            self.tween = Tween::settled(1.0, Duration::ZERO, self.reduce_motion);
        }
    }

    /// Returns `true` while the crossfade still runs at `now`.
    pub(crate) fn active_at(&self, now: Instant) -> bool {
        self.tween.active_at(now)
    }

    /// Returns the crossfade phase at `now`: `0` is the old text, `1` the new text.
    pub(crate) fn phase_at(&self, now: Instant) -> f32 {
        self.tween.value_at(now)
    }

    /// Returns the new Step text.
    pub(crate) fn shown(&self) -> Option<&str> {
        self.shown.as_deref()
    }

    /// Returns the old Step text during a crossfade.
    pub(crate) fn previous(&self) -> Option<&str> {
        self.previous.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use zaino_protocol::{SessionProgress, SessionStateKind, SessionStep, StepEntry, StepStatus};

    use super::{
        MAX_PLAN_SEGMENTS, PlanSegments, ProgressView, STEP_TEXT_FADE, SessionStateView,
        StepTextFade,
    };
    use crate::theme::colors;

    fn step(position: usize, entries: Vec<StepEntry>) -> SessionProgress {
        let text = entries
            .iter()
            .find(|entry| entry.status == StepStatus::Current)
            .map_or_else(String::new, |entry| entry.text.clone());
        SessionProgress {
            step: Some(SessionStep {
                position,
                count: entries.len(),
                text,
                entries,
            }),
            ..SessionProgress::default()
        }
    }

    fn entry(text: &str, status: StepStatus) -> StepEntry {
        StepEntry {
            text: text.to_owned(),
            status,
        }
    }

    #[test]
    fn step_view_keeps_daemon_position_text_and_segment_statuses() {
        let progress = step(
            2,
            vec![
                entry("Read spec", StepStatus::Done),
                entry("Add a GPUI test", StepStatus::Current),
                entry("Run checks", StepStatus::Rest),
                entry("Commit", StepStatus::Rest),
            ],
        );
        let view = ProgressView::from_session(Some(&progress), SessionStateKind::Running);

        assert_eq!(
            view,
            ProgressView::Step(super::StepView {
                position: 2,
                count: 4,
                text: "Add a GPUI test".to_owned(),
                segments: PlanSegments::Segmented(vec![
                    StepStatus::Done,
                    StepStatus::Current,
                    StepStatus::Rest,
                    StepStatus::Rest,
                ]),
            })
        );
        assert_eq!(view.step_text(), Some("Add a GPUI test"));
    }

    #[test]
    fn plan_with_more_than_twelve_entries_uses_one_bar() {
        let twelve: Vec<_> = (0..MAX_PLAN_SEGMENTS)
            .map(|index| entry(&format!("Step {index}"), StepStatus::Rest))
            .collect();
        let view = ProgressView::from_session(Some(&step(1, twelve)), SessionStateKind::Running);
        let ProgressView::Step(view) = view else {
            unreachable!("Step view expected");
        };
        assert!(matches!(
            view.segments,
            PlanSegments::Segmented(ref statuses) if statuses.len() == MAX_PLAN_SEGMENTS
        ));

        let mut thirteen: Vec<_> = (0..MAX_PLAN_SEGMENTS)
            .map(|index| entry(&format!("Step {index}"), StepStatus::Done))
            .collect();
        thirteen.push(entry("Step 12", StepStatus::Current));
        let view = ProgressView::from_session(Some(&step(13, thirteen)), SessionStateKind::Running);
        let ProgressView::Step(view) = view else {
            unreachable!("Step view expected");
        };
        assert_eq!(view.position, 13);
        assert_eq!(view.count, 13);
        assert_eq!(view.text, "Step 12");
        assert_eq!(
            view.segments,
            PlanSegments::Bar {
                done: MAX_PLAN_SEGMENTS,
                total: MAX_PLAN_SEGMENTS + 1,
            }
        );
    }

    #[test]
    fn no_step_shows_session_state_for_each_state() {
        let empty = SessionProgress::default();
        let cases = [
            (SessionStateKind::NeedsYou, "Needs you", colors::ACCENT),
            (SessionStateKind::Running, "Running", colors::SUCCESS),
            (
                SessionStateKind::WaitingForReply,
                "Waiting for reply",
                colors::INFO,
            ),
            (SessionStateKind::Error, "Error", colors::DANGER),
            (SessionStateKind::Idle, "Idle", colors::IDLE),
        ];
        for (state, label, color) in cases {
            for progress in [None, Some(&empty)] {
                let view = ProgressView::from_session(progress, state);
                assert_eq!(
                    view,
                    ProgressView::State(SessionStateView {
                        state,
                        label,
                        color,
                    })
                );
                assert_eq!(view.step_text(), None);
            }
        }
    }

    #[test]
    fn step_text_change_crossfades_over_160ms() {
        let t0 = Instant::now();
        let mut fade = StepTextFade::new(false);
        fade.update(Some("First"), t0);
        assert_eq!(fade.shown(), Some("First"));
        assert_eq!(fade.previous(), None);
        assert!(!fade.active_at(t0));

        fade.update(Some("Second"), t0);
        assert_eq!(fade.shown(), Some("Second"));
        assert_eq!(fade.previous(), Some("First"));
        assert!(fade.active_at(t0));
        assert!((fade.phase_at(t0) - 0.0).abs() < 1e-4);

        let mid = fade.phase_at(t0 + STEP_TEXT_FADE / 2);
        assert!(mid > 0.0 && mid < 1.0);
        assert!(!fade.active_at(t0 + STEP_TEXT_FADE));
        assert!((fade.phase_at(t0 + STEP_TEXT_FADE) - 1.0).abs() < 1e-4);

        // A new Step during the crossfade starts from the current phase.
        let t1 = Instant::now();
        let mut fade = StepTextFade::new(false);
        fade.update(Some("One"), t1);
        fade.update(Some("Two"), t1);
        let mid_time = t1 + Duration::from_millis(80);
        let mid_phase = fade.phase_at(mid_time);
        fade.update(Some("Three"), mid_time);
        assert_eq!(fade.shown(), Some("Three"));
        assert_eq!(fade.previous(), Some("Two"));
        assert!((fade.phase_at(mid_time) - mid_phase).abs() < 1e-4);
    }

    #[test]
    fn reduce_motion_disables_step_text_crossfade() {
        let t0 = Instant::now();
        let mut fade = StepTextFade::new(true);
        fade.update(Some("First"), t0);
        fade.update(Some("Second"), t0);
        assert_eq!(fade.shown(), Some("Second"));
        assert!(!fade.active_at(t0));
        assert!((fade.phase_at(t0) - 1.0).abs() < 1e-4);

        let mut fade = StepTextFade::new(false);
        fade.update(Some("First"), t0);
        fade.update(Some("Second"), t0);
        assert!(fade.active_at(t0));
        fade.set_reduce_motion(true);
        assert!(!fade.active_at(t0));
        assert!((fade.phase_at(t0) - 1.0).abs() < 1e-4);
    }
}
