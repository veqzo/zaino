//! Test-only render and frame counters for redraw budget tests.
//!
//! This module is compiled only in debug test builds. Release builds have no
//! counter storage and the `count_render!` call sites compile to nothing.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use gpui::{TestBackgroundExecutorExt as _, VisualTestContext};

/// A Client area whose renders are counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum View {
    Shell,
    Sidebar,
    TabBar,
    Session,
    Composer,
    Field,
    Lineups,
    UsageSidebar,
    UsageTable,
    OfflineBar,
    RightPanel,
    Settings,
    AgentConfig,
    EffectiveConfig,
    Orb,
    Thinking,
    PulseRing,
    PixelWave,
    PixelBar,
    Palette,
    ContextMenu,
    Toast,
    Island,
    TicketDetails,
    PinDialog,
    SkillPackages,
    SyncPopover,
    PackageDialog,
    Triggers,
    HoldDelete,
}

impl View {
    pub(crate) const ALL: [Self; 30] = [
        Self::Shell,
        Self::Sidebar,
        Self::TabBar,
        Self::Session,
        Self::Composer,
        Self::Field,
        Self::Lineups,
        Self::UsageSidebar,
        Self::UsageTable,
        Self::OfflineBar,
        Self::RightPanel,
        Self::Settings,
        Self::AgentConfig,
        Self::EffectiveConfig,
        Self::Orb,
        Self::Thinking,
        Self::PulseRing,
        Self::PixelWave,
        Self::PixelBar,
        Self::Palette,
        Self::ContextMenu,
        Self::Toast,
        Self::Island,
        Self::TicketDetails,
        Self::PinDialog,
        Self::SkillPackages,
        Self::SyncPopover,
        Self::PackageDialog,
        Self::Triggers,
        Self::HoldDelete,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Sidebar => "sidebar",
            Self::TabBar => "tab bar",
            Self::Session => "session",
            Self::Composer => "composer",
            Self::Field => "text field",
            Self::Lineups => "lineups",
            Self::UsageSidebar => "usage sidebar",
            Self::UsageTable => "usage table",
            Self::OfflineBar => "offline bar",
            Self::RightPanel => "right panel",
            Self::Settings => "settings",
            Self::AgentConfig => "agent config",
            Self::EffectiveConfig => "effective config",
            Self::Orb => "orb",
            Self::Thinking => "thinking",
            Self::PulseRing => "pulse ring",
            Self::PixelWave => "pixel wave",
            Self::PixelBar => "pixel bar",
            Self::Palette => "palette",
            Self::ContextMenu => "context menu",
            Self::Toast => "toast",
            Self::Island => "island",
            Self::TicketDetails => "ticket details",
            Self::PinDialog => "pin dialog",
            Self::SkillPackages => "skill packages",
            Self::SyncPopover => "sync popover",
            Self::PackageDialog => "package dialog",
            Self::Triggers => "triggers",
            Self::HoldDelete => "hold delete",
        }
    }
}

thread_local! {
    pub(crate) static MESSAGE_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static RENDERS: RefCell<BTreeMap<View, usize>> = const { RefCell::new(BTreeMap::new()) };
}

pub(crate) fn record_render(view: View) {
    RENDERS.with(|counts| {
        *counts.borrow_mut().entry(view).or_insert(0) += 1;
    });
}

/// Clears every render counter. Call this after setup has settled.
pub(crate) fn reset() {
    MESSAGE_BYTES.set(0);
    RENDERS.with(|counts| counts.borrow_mut().clear());
}

fn snapshot() -> BTreeMap<View, usize> {
    RENDERS.with(|counts| counts.borrow().clone())
}

/// One fixed test-clock frame step (60 Hz).
pub(crate) const FRAME: Duration = Duration::from_millis(16);

/// Renders per view and requested frames for a measured period.
#[derive(Clone, Debug, Default)]
pub(crate) struct Measurement {
    renders: BTreeMap<View, usize>,
    frame_requests: usize,
}

impl Measurement {
    /// Returns how often `view` rendered in the measured period.
    pub(crate) fn renders(&self, view: View) -> usize {
        self.renders.get(&view).copied().unwrap_or(0)
    }

    /// Returns the total number of view renders in the period.
    pub(crate) fn total_renders(&self) -> usize {
        self.renders.values().sum()
    }

    /// Fails when `view` rendered more often than its budget.
    #[track_caller]
    pub(crate) fn assert_render_budget(&self, view: View, budget: usize, lower_in: &str) {
        let actual = self.renders(view);
        let hint = if lower_in.is_empty() {
            String::new()
        } else {
            format!(" (lower it in {lower_in})")
        };
        assert!(
            actual <= budget,
            "{} rendered {actual} times, budget is {budget}{hint}",
            view.label()
        );
    }

    /// Fails when more animation frames were requested than the budget allows.
    #[track_caller]
    pub(crate) fn assert_frame_budget(&self, budget: usize, lower_in: &str) {
        let actual = self.frame_requests;
        let hint = if lower_in.is_empty() {
            String::new()
        } else {
            format!(" (lower it in {lower_in})")
        };
        assert!(
            actual <= budget,
            "{actual} animation frames requested, budget is {budget}{hint}"
        );
    }
}

impl fmt::Display for Measurement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "frames requested {}", self.frame_requests)?;
        for view in View::ALL {
            write!(f, ", {} {}", view.label(), self.renders(view))?;
        }
        Ok(())
    }
}

/// Measures renders per view and requested frames for `duration` on the test clock.
///
/// Each step advances the test clock by one [`FRAME`], delivers the queued
/// frame callbacks, runs pending foreground work and draws at most one frame. When `runtime` is given,
/// it is yielded once per step so async Daemon work can reach the shell the
/// way it does while the Client runs.
pub(crate) fn measure(
    view: &mut VisualTestContext,
    runtime: Option<&tokio::runtime::Runtime>,
    duration: Duration,
) -> Measurement {
    measure_with(view, runtime, duration, |_| {})
}

/// Like [`measure`], and runs `on_step` once per test-clock frame before the
/// queued frame callbacks are delivered.
pub(crate) fn measure_with(
    view: &mut VisualTestContext,
    runtime: Option<&tokio::runtime::Runtime>,
    duration: Duration,
    mut on_step: impl FnMut(&mut VisualTestContext),
) -> Measurement {
    reset();
    let mut frame_requests = 0;
    let steps = duration.as_nanos().div_ceil(FRAME.as_nanos());
    for _ in 0..steps {
        view.background_executor().advance_clock(FRAME);
        on_step(view);
        frame_requests += view.update(gpui::Window::run_next_frame_callbacks);
        view.run_until_parked();
        if let Some(runtime) = runtime {
            runtime.block_on(async { tokio::task::yield_now().await });
            view.run_until_parked();
        }
        // One display frame per step, as on a screen.
        view.run_frame();
    }
    Measurement {
        renders: snapshot(),
        frame_requests,
    }
}

/// Snapshots the counters after actions that are not driven by the test clock.
pub(crate) fn measurement(frame_requests: usize) -> Measurement {
    Measurement {
        renders: snapshot(),
        frame_requests,
    }
}
