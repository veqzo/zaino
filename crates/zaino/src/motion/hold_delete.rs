//! Pure hold-to-delete math (`DESIGN.md` §4.12, §5.4 B).

use std::time::Duration;

use super::dither::BAYER_4X4;

/// Hold progress fill duration (`DESIGN.md` §5.4 B).
pub const HOLD_FILL: Duration = Duration::from_millis(1600);
/// Release drain duration (`DESIGN.md` §5.4 B).
pub const HOLD_DRAIN: Duration = Duration::from_millis(350);
/// Delay before the dialog closes after completion (`DESIGN.md` §5.4 B).
pub const HOLD_CLOSE_DELAY: Duration = Duration::from_millis(900);
/// Hold bar column count, including every fifth gap column (`DESIGN.md` §5.4 B).
pub const HOLD_COLS: usize = 81;
/// Hold bar row count (`DESIGN.md` §5.4 B).
pub const HOLD_ROWS: usize = 12;
/// Hold bar width in logical pixels at 100% scale (`DESIGN.md` §4.12, §5.4 B).
pub const HOLD_WIDTH: f32 = 406.0;
/// Dithered front soft-edge width in logical pixels (`DESIGN.md` §5.4 B).
pub const HOLD_SOFT_EDGE: f32 = 120.0;

const COMPLETION_EPSILON_SECS: f64 = 1e-6;

/// One lit pixel cell of the hold bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldCell {
    /// Column index in `0..HOLD_COLS`.
    pub col: usize,
    /// Row index in `0..HOLD_ROWS`.
    pub row: usize,
}

/// Lifecycle phase of a hold-to-delete interaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldPhase {
    /// Nothing is held and the bar is empty.
    Idle,
    /// The pointer or a key is held and the bar fills.
    Holding,
    /// The pointer or key was released and the bar drains.
    Draining,
    /// The bar reached the end; the completion display is running.
    Complete,
}

/// State changes produced by one [`HoldState::advance`] step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HoldStep {
    /// The bar reached the end during this step.
    pub completed: bool,
    /// The completion display ended during this step.
    pub closed: bool,
}

/// Pure hold-to-delete state machine.
///
/// A hold starts from the current progress, release drains from the current progress, and
/// completion latches so the completion action can run only once (`DESIGN.md` §4.12, §5.4 B).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HoldState {
    progress: f64,
    phase: HoldPhase,
    close_elapsed: Duration,
    closed: bool,
}

impl HoldState {
    /// Creates the empty idle state.
    #[must_use]
    pub const fn idle() -> Self {
        Self {
            progress: 0.0,
            phase: HoldPhase::Idle,
            close_elapsed: Duration::ZERO,
            closed: false,
        }
    }

    /// Current fill progress in `0.0..=1.0`.
    #[must_use]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "progress is clamped to 0..=1 and only rendered at f32 precision"
    )]
    pub fn progress(&self) -> f32 {
        self.progress as f32
    }

    /// Current lifecycle phase.
    #[must_use]
    pub const fn phase(&self) -> HoldPhase {
        self.phase
    }

    /// Whether the bar reached the end.
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        matches!(self.phase, HoldPhase::Complete)
    }

    /// Whether the completion display ended.
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// Whether the hold is currently filling or draining.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        matches!(self.phase, HoldPhase::Holding | HoldPhase::Draining)
    }

    /// Starts or resumes holding from the current progress.
    pub fn hold(&mut self) {
        if self.closed || self.is_complete() {
            return;
        }
        self.phase = HoldPhase::Holding;
    }

    /// Releases a hold and starts draining from the current progress.
    pub fn release(&mut self) {
        match self.phase {
            HoldPhase::Holding if self.progress > 0.0 => self.phase = HoldPhase::Draining,
            HoldPhase::Holding => {
                self.progress = 0.0;
                self.phase = HoldPhase::Idle;
            }
            HoldPhase::Idle | HoldPhase::Draining | HoldPhase::Complete => {}
        }
    }

    /// Advances the state machine by `elapsed`.
    ///
    /// The returned flags mark the single step that reaches completion and the single step
    /// that finishes the 900 ms completion display.
    pub fn advance(&mut self, elapsed: Duration) -> HoldStep {
        let mut step = HoldStep::default();
        if elapsed.is_zero() || self.closed {
            return step;
        }
        match self.phase {
            HoldPhase::Idle => {}
            HoldPhase::Holding => {
                let needed = (1.0 - self.progress).max(0.0) * HOLD_FILL.as_secs_f64();
                let delta = elapsed.as_secs_f64();
                if delta + COMPLETION_EPSILON_SECS >= needed {
                    self.progress = 1.0;
                    self.phase = HoldPhase::Complete;
                    step.completed = true;
                    let carry = Duration::from_secs_f64((delta - needed).max(0.0));
                    self.advance_close(carry, &mut step);
                } else {
                    self.progress = (self.progress + delta / HOLD_FILL.as_secs_f64()).min(1.0);
                }
            }
            HoldPhase::Draining => {
                let needed = self.progress * HOLD_DRAIN.as_secs_f64();
                let delta = elapsed.as_secs_f64();
                if delta + COMPLETION_EPSILON_SECS >= needed {
                    self.progress = 0.0;
                    self.phase = HoldPhase::Idle;
                } else {
                    self.progress = (self.progress - delta / HOLD_DRAIN.as_secs_f64()).max(0.0);
                }
            }
            HoldPhase::Complete => self.advance_close(elapsed, &mut step),
        }
        step
    }

    fn advance_close(&mut self, elapsed: Duration, step: &mut HoldStep) {
        if self.closed || elapsed.is_zero() {
            return;
        }
        self.close_elapsed = self.close_elapsed.saturating_add(elapsed);
        if self.close_elapsed >= HOLD_CLOSE_DELAY {
            self.closed = true;
            step.closed = true;
        }
    }

    /// Label shown in the hold button for the current state.
    #[must_use]
    pub fn label(&self) -> String {
        hold_label(self.progress(), self.is_complete())
    }
}

/// Returns the hold button label for `progress` and completion state (`DESIGN.md` §5.4 B).
#[must_use]
pub fn hold_label(progress: f32, complete: bool) -> String {
    if complete {
        return "✓ Worktree deleted".to_owned();
    }
    if progress <= 0.0 {
        return "Hold to delete".to_owned();
    }
    let remaining = (1.0 - progress.clamp(0.0, 1.0)) * HOLD_FILL.as_secs_f32();
    format!("Deleting in {remaining:.1}s")
}

/// Computes the lit hold-bar cells for `progress`.
///
/// The bar has 81 columns × 12 rows on a 5px grid with 4px squares and leaves every fifth
/// column empty as a gap. Without Reduce motion, `front = p * (406 + 120)` and a pixel is
/// lit when `(front - px) / 120` exceeds its Bayer threshold (`DESIGN.md` §5.4 B). Under
/// Reduce motion the dithered front is replaced by a flat edge at `p * 406`, while the hold
/// duration stays 1600 ms.
#[expect(
    clippy::cast_precision_loss,
    reason = "fixed 81x12 bar grid indices fit exactly in f32"
)]
#[must_use]
pub fn hold_cells(progress: f32, reduce_motion: bool) -> Vec<HoldCell> {
    let progress = progress.clamp(0.0, 1.0);
    let front = if reduce_motion {
        progress * HOLD_WIDTH
    } else {
        progress * (HOLD_WIDTH + HOLD_SOFT_EDGE)
    };
    let mut cells = Vec::new();
    for row in 0..HOLD_ROWS {
        for col in 0..HOLD_COLS {
            if col % 5 == 4 {
                continue;
            }
            let px = col as f32 * 5.0 + 1.0;
            let lit = if reduce_motion {
                px <= front
            } else {
                let index = (col % 4) + 4 * (row % 4);
                let threshold = (f32::from(BAYER_4X4[index]) + 0.5) / 16.0;
                (front - px) / HOLD_SOFT_EDGE > threshold
            };
            if lit {
                cells.push(HoldCell { col, row });
            }
        }
    }
    cells
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        HOLD_COLS, HOLD_DRAIN, HOLD_FILL, HOLD_ROWS, HoldPhase, HoldState, hold_cells, hold_label,
    };

    #[test]
    fn hold_fills_in_1600ms_and_release_drains_in_350ms() {
        let mut state = HoldState::idle();
        assert_eq!(state.phase(), HoldPhase::Idle);
        assert_eq!(state.label(), "Hold to delete");
        assert_eq!(HOLD_FILL, Duration::from_millis(1600));
        assert_eq!(HOLD_DRAIN, Duration::from_millis(350));

        state.hold();
        let step = state.advance(Duration::from_millis(800));
        assert!(!step.completed);
        assert!((state.progress() - 0.5).abs() < 1e-4);
        assert_eq!(state.label(), "Deleting in 0.8s");

        state.release();
        assert_eq!(state.phase(), HoldPhase::Draining);
        state.advance(Duration::from_millis(100));
        assert!((state.progress() - (0.5 - 100.0 / 350.0)).abs() < 1e-4);
        state.advance(Duration::from_millis(74));
        assert!(state.progress() > 0.0);
        let step = state.advance(Duration::from_millis(1));
        assert!(!step.completed);
        assert!(state.progress().abs() <= f32::EPSILON);
        assert_eq!(state.phase(), HoldPhase::Idle);
        assert_eq!(state.label(), "Hold to delete");
    }

    #[test]
    fn release_shortly_before_the_end_never_completes_and_rehold_continues() {
        let mut state = HoldState::idle();
        state.hold();
        let step = state.advance(Duration::from_millis(1550));
        assert!(!step.completed);
        assert!(state.progress() > 0.95);

        state.release();
        let step = state.advance(Duration::from_millis(400));
        assert!(!step.completed);
        assert_eq!(state.phase(), HoldPhase::Idle);
        assert!(state.progress().abs() <= f32::EPSILON);

        state.hold();
        state.advance(Duration::from_millis(800));
        state.release();
        state.advance(Duration::from_millis(50));
        let held_after_drain = state.progress();
        assert!((held_after_drain - (0.5 - 50.0 / 350.0)).abs() < 1e-4);
        state.hold();
        assert_eq!(state.phase(), HoldPhase::Holding);
        state.advance(Duration::from_millis(800));
        assert!((state.progress() - (held_after_drain + 0.5)).abs() < 1e-4);
        assert_eq!(state.phase(), HoldPhase::Holding);
    }

    #[test]
    fn completion_happens_once_and_closes_900ms_later() {
        let mut state = HoldState::idle();
        state.hold();
        let step = state.advance(Duration::from_millis(1600));
        assert!(step.completed);
        assert!(!step.closed);
        assert!((state.progress() - 1.0).abs() <= 1e-6);
        assert_eq!(state.phase(), HoldPhase::Complete);
        assert_eq!(state.label(), "✓ Worktree deleted");

        state.release();
        state.hold();
        let step = state.advance(Duration::from_millis(899));
        assert!(!step.completed);
        assert!(!step.closed);
        let step = state.advance(Duration::from_millis(1));
        assert!(!step.completed);
        assert!(step.closed);
        assert!(state.is_closed());
        let step = state.advance(Duration::from_millis(500));
        assert!(!step.closed);
    }

    #[test]
    fn labels_follow_the_design_states() {
        assert_eq!(hold_label(0.0, false), "Hold to delete");
        assert_eq!(hold_label(0.25, false), "Deleting in 1.2s");
        assert_eq!(hold_label(0.625, false), "Deleting in 0.6s");
        assert_eq!(hold_label(1.0, true), "✓ Worktree deleted");
    }

    #[test]
    fn hold_cells_use_the_81x12_grid_gaps_and_bayer_front() {
        assert_eq!((HOLD_COLS, HOLD_ROWS), (81, 12));
        assert_eq!(hold_cells(0.0, false), Vec::new());
        let full = hold_cells(1.0, false);
        assert_eq!(full.len(), (81 - 16) * 12);
        assert!(full.iter().all(|cell| cell.col % 5 != 4));

        let half = hold_cells(0.5, false);
        assert!(half.iter().all(|cell| cell.col % 5 != 4));
        let lit =
            |col: usize, row: usize| half.iter().any(|cell| cell.col == col && cell.row == row);
        assert!(lit(0, 0));
        assert!(lit(28, 5));
        assert!(lit(40, 0));
        assert!(!lit(40, 1));
        assert!(half.len() < full.len());
    }

    #[test]
    fn hold_cells_drop_the_wave_under_reduce_motion() {
        let reduced = hold_cells(0.5, true);
        assert_ne!(reduced.len(), 0);
        assert!(reduced.iter().all(|cell| cell.col <= 40));
        assert!(reduced.iter().any(|cell| cell.col == 40 && cell.row == 1));
        assert_eq!(hold_cells(1.0, true).len(), (81 - 16) * 12);
        assert_eq!(hold_cells(0.0, true), Vec::new());
    }
}
