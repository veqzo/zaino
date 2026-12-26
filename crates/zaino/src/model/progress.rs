//! Pure Session Progress view model for the Step part (`DESIGN.md` §16.1, §16.3, §16.7).

use std::time::{Duration, Instant};

use zaino_protocol::{
    BindingSource, ParentSpec, SessionProgress, SessionStateKind, SessionStep, SpecCounts,
    StepStatus, TicketBinding, TicketError, TicketSnapshot, TicketState,
};

use crate::motion::Tween;
use crate::theme::{ColorToken, colors};

/// Maximum number of plan segments shown in the composer pill before one bar replaces them.
pub(crate) const MAX_PLAN_SEGMENTS: usize = 12;

/// Diameter of the stale warning dot after the Ticket number (`DESIGN.md` §16.1).
pub(crate) const STALE_DOT_SIZE: f32 = 4.0;

/// Flex shrink weight for Step text: it truncates first (`DESIGN.md` §16.3).
pub(crate) const STEP_TEXT_FLEX_SHRINK: f32 = 1000.0;
/// Flex shrink weight for Spec title: it truncates after Step text.
pub(crate) const SPEC_TITLE_FLEX_SHRINK: f32 = 10.0;
/// Flex shrink weight for Ticket title: it truncates last.
pub(crate) const TICKET_TITLE_FLEX_SHRINK: f32 = 1.0;

/// Crossfade duration for Step text changes (`DESIGN.md` §16.7).
pub(crate) const STEP_TEXT_FADE: Duration = Duration::from_millis(160);

/// Sidebar Session row height with the progress line off (`DESIGN.md` §4.1, §16.2).
pub(crate) const SIDEBAR_ROW_HEIGHT_SINGLE: f32 = 28.0;
/// Sidebar Session row height with the progress line on (`DESIGN.md` §16.2).
pub(crate) const SIDEBAR_ROW_HEIGHT_PROGRESS: f32 = 40.0;
/// Row height transition duration (`DESIGN.md` §16.7).
pub(crate) const SIDEBAR_ROW_HEIGHT_DURATION: Duration = Duration::from_millis(200);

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

/// Ticket fragment of the sidebar Session row second line (`DESIGN.md` §16.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SidebarTicket {
    /// No Ticket binding: the line shows only the Step part.
    Hidden,
    /// Bound Ticket number, with the stale mark when the last refresh failed.
    Bound {
        /// Bound issue number.
        number: u64,
        /// True when the last refresh failed or paused.
        stale: bool,
        /// Tooltip for the stale warning dot.
        stale_tooltip: Option<String>,
    },
}

/// Second line of a sidebar Session row (`DESIGN.md` §16.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SidebarProgressLine {
    /// Ticket number fragment, or hidden when there is no binding.
    pub(crate) ticket: SidebarTicket,
    /// One-based Step position and plan count, when the Session has a Step.
    pub(crate) position: Option<String>,
    /// Step text, or the Session state label when there is no Step.
    pub(crate) text: String,
}

impl SidebarProgressLine {
    /// Builds the sidebar Step part from the shared Step and Session state view model.
    pub(crate) fn from_view(view: &ProgressView) -> Self {
        match view {
            ProgressView::Step(step) => Self {
                ticket: SidebarTicket::Hidden,
                position: Some(format!("{}/{}", step.position, step.count)),
                text: zaino_protocol::progress_text(&step.text),
            },
            ProgressView::State(state) => Self {
                ticket: SidebarTicket::Hidden,
                position: None,
                text: state.label.to_owned(),
            },
        }
    }

    /// Builds the sidebar line with the Ticket part and Step part.
    pub(crate) fn from_progress(view: &SessionProgressView) -> Self {
        let line = Self::from_view(&view.step);
        let ticket = match &view.ticket {
            TicketPartView::SessionTitle(_) => SidebarTicket::Hidden,
            TicketPartView::Bound {
                number,
                stale,
                stale_tooltip,
                ..
            }
            | TicketPartView::NumberOnly {
                number,
                stale,
                stale_tooltip,
            } => SidebarTicket::Bound {
                number: *number,
                stale: *stale,
                stale_tooltip: stale_tooltip.clone(),
            },
            TicketPartView::Unavailable { number } => SidebarTicket::Bound {
                number: *number,
                stale: false,
                stale_tooltip: None,
            },
        };
        Self { ticket, ..line }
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
            text: zaino_protocol::progress_text(&step.text),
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

/// Ticket part of Session Progress (`DESIGN.md` §16.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TicketPartView {
    /// No binding, GitHub off, or no GitHub remote: show the Session title.
    SessionTitle(String),
    /// Bound Ticket with a known title.
    Bound {
        /// Parent Spec title, when the Ticket has a parent Spec.
        spec_title: Option<String>,
        /// Bound issue number.
        number: u64,
        /// Ticket title.
        title: String,
        /// Child counts, when the bound issue itself is a Spec.
        counts: Option<SpecCounts>,
        /// True when the bound Ticket is closed.
        closed: bool,
        /// True when the last refresh failed or paused.
        stale: bool,
        /// Tooltip for the stale warning dot.
        stale_tooltip: Option<String>,
    },
    /// Setup error without a cached title, or data not read yet: `#42` only.
    NumberOnly {
        /// Bound issue number.
        number: u64,
        /// True when the last refresh failed or paused.
        stale: bool,
        /// Tooltip for the stale warning dot.
        stale_tooltip: Option<String>,
    },
    /// Ticket is unavailable (`404`): `#42 · Ticket unavailable`.
    Unavailable {
        /// Bound issue number.
        number: u64,
    },
}

impl TicketPartView {
    /// Builds the Ticket part from the Daemon's Session Progress and Session title.
    pub(crate) fn from_session(
        progress: Option<&SessionProgress>,
        session_title: &str,
        now_ms: u64,
    ) -> Self {
        let Some(progress) = progress else {
            return Self::SessionTitle(session_title.to_owned());
        };
        let Some(binding) = progress.binding.as_ref() else {
            return Self::SessionTitle(session_title.to_owned());
        };
        let snapshot = &progress.github;
        if snapshot.error_reason == Some(TicketError::NotFound) {
            return Self::Unavailable {
                number: binding.number,
            };
        }
        let stale = is_stale(snapshot);
        let stale_tooltip = stale.then(|| {
            format!(
                "Last updated {}",
                last_updated_text(snapshot.last_updated_ms, now_ms)
            )
        });
        match snapshot.ticket.as_ref() {
            Some(ticket) => Self::Bound {
                spec_title: ticket
                    .spec
                    .as_ref()
                    .map(|spec| zaino_protocol::progress_text(&spec.title)),
                number: binding.number,
                title: zaino_protocol::progress_text(&ticket.title),
                counts: ticket.counts.clone(),
                closed: ticket.state == TicketState::Closed,
                stale,
                stale_tooltip,
            },
            None => Self::NumberOnly {
                number: binding.number,
                stale,
                stale_tooltip,
            },
        }
    }

    /// Returns `true` when this Session has a Ticket binding.
    pub(crate) fn has_binding(&self) -> bool {
        !matches!(self, Self::SessionTitle(_))
    }

    /// Returns the bound issue number, when there is a binding.
    #[cfg(test)]
    pub(crate) fn number(&self) -> Option<u64> {
        match self {
            Self::SessionTitle(_) => None,
            Self::Bound { number, .. }
            | Self::NumberOnly { number, .. }
            | Self::Unavailable { number } => Some(*number),
        }
    }

    /// Formats the Ticket part with the text of `DESIGN.md` §16.1.
    #[cfg(test)]
    pub(crate) fn display_text(&self) -> String {
        match self {
            Self::SessionTitle(title) => title.clone(),
            Self::Bound {
                spec_title,
                number,
                title,
                counts,
                closed,
                ..
            } => {
                let mut text = if let Some(spec_title) = spec_title {
                    format!("{spec_title} › #{number} {title}")
                } else if let Some(counts) = counts {
                    format!(
                        "#{number} {title} · {}/{} done",
                        counts.closed, counts.total
                    )
                } else {
                    format!("#{number} {title}")
                };
                if *closed {
                    text.push_str(" · closed");
                }
                text
            }
            Self::NumberOnly { number, .. } => format!("#{number}"),
            Self::Unavailable { number } => format!("#{number} · Ticket unavailable"),
        }
    }
}

/// Combined Ticket part and Step part for one Session (`DESIGN.md` §16).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionProgressView {
    /// Ticket part shown before the Step part.
    pub(crate) ticket: TicketPartView,
    /// Step part or Session state fallback.
    pub(crate) step: ProgressView,
}

impl SessionProgressView {
    /// Builds both parts from the Daemon's Session Progress and Session metadata.
    pub(crate) fn from_session(
        progress: Option<&SessionProgress>,
        state: SessionStateKind,
        session_title: &str,
        now_ms: u64,
        show_github_tickets: bool,
    ) -> Self {
        Self {
            ticket: TicketPartView::from_session(
                progress.filter(|_| show_github_tickets),
                session_title,
                now_ms,
            ),
            step: ProgressView::from_session(progress, state),
        }
    }

    /// Builds the second line of the sidebar Session row.
    pub(crate) fn sidebar_line(&self) -> SidebarProgressLine {
        SidebarProgressLine::from_progress(self)
    }
}

/// Spec row of Ticket details (`DESIGN.md` §16.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpecDetailsView {
    /// Spec issue number.
    pub(crate) number: u64,
    /// Spec title.
    pub(crate) title: String,
    /// Closed child Tickets.
    pub(crate) closed: u64,
    /// All child Tickets.
    pub(crate) total: u64,
}

impl SpecDetailsView {
    /// Formats the Spec row value with the text of `DESIGN.md` §16.4.
    pub(crate) fn display_text(&self) -> String {
        format!(
            "#{} {} · {}/{} done",
            self.number, self.title, self.closed, self.total
        )
    }
}

/// Ticket details popover rows (`DESIGN.md` §16.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TicketDetailsView {
    /// Bound issue number.
    pub(crate) number: u64,
    /// Header: `#42 Ticket title`, `#42`, or `#42 · Ticket unavailable`.
    pub(crate) header: String,
    /// True when GitHub reported the Ticket as not found.
    pub(crate) unavailable: bool,
    /// Parent Spec, or the bound Spec's own progress.
    pub(crate) spec: Option<SpecDetailsView>,
    /// Ticket state (`open` or `closed`), when known.
    pub(crate) state: Option<&'static str>,
    /// Human label for the binding source.
    pub(crate) bound_by: &'static str,
    /// Step row text: `N/M · Step text` or `no plan · Session state`.
    pub(crate) step: String,
    /// Relative time of the last successful Ticket read.
    pub(crate) last_updated: String,
    /// Failure reason shown with the stale mark or error.
    pub(crate) failure_reason: Option<String>,
    /// One recovery step for the failure reason.
    pub(crate) recovery_step: Option<String>,
    /// GitHub issue URL for **Open on GitHub**, absent when the repository is invalid.
    pub(crate) ticket_url: Option<String>,
}

impl TicketDetailsView {
    /// Builds the Ticket details rows, or `None` when the Session has no binding.
    pub(crate) fn from_session(
        progress: Option<&SessionProgress>,
        state: SessionStateKind,
        now_ms: u64,
    ) -> Option<Self> {
        let progress = progress?;
        let binding = progress.binding.as_ref()?;
        let snapshot = &progress.github;
        let ticket = snapshot.ticket.as_ref();
        let unavailable = snapshot.error_reason == Some(TicketError::NotFound);
        let header = if unavailable {
            format!("#{} · Ticket unavailable", binding.number)
        } else if let Some(ticket) = ticket {
            format!(
                "#{} {}",
                binding.number,
                zaino_protocol::progress_text(&ticket.title)
            )
        } else {
            format!("#{}", binding.number)
        };
        let spec = ticket.and_then(|ticket| {
            ticket
                .spec
                .as_ref()
                .map(SpecDetailsView::from_parent)
                .or_else(|| {
                    ticket.counts.as_ref().map(|counts| SpecDetailsView {
                        number: binding.number,
                        title: zaino_protocol::progress_text(&ticket.title),
                        closed: counts.closed,
                        total: counts.total,
                    })
                })
        });
        let state_label = ticket.map(|ticket| match ticket.state {
            TicketState::Open => "open",
            TicketState::Closed => "closed",
        });
        let step = match ProgressView::from_session(Some(progress), state) {
            ProgressView::Step(step) => {
                format!(
                    "{}/{} · {}",
                    step.position,
                    step.count,
                    zaino_protocol::progress_text(&step.text)
                )
            }
            ProgressView::State(session_state) => format!("no plan · {}", session_state.label),
        };
        let failure_reason = snapshot
            .error_reason
            .map(|error| failure_reason_text(error).to_owned())
            .or_else(|| snapshot.stale.then(|| "refresh paused".to_owned()));
        Some(Self {
            number: binding.number,
            header,
            unavailable,
            spec,
            state: state_label,
            bound_by: binding_source_label(binding.source),
            step,
            last_updated: last_updated_text(snapshot.last_updated_ms, now_ms),
            failure_reason,
            recovery_step: snapshot
                .error_reason
                .and_then(|error| recovery_step_text(error).map(str::to_owned)),
            ticket_url: ticket_url(binding),
        })
    }
}

impl SpecDetailsView {
    fn from_parent(parent: &ParentSpec) -> Self {
        Self {
            number: parent.number,
            title: zaino_protocol::progress_text(&parent.title),
            closed: parent.counts.closed,
            total: parent.counts.total,
        }
    }
}

fn is_stale(snapshot: &TicketSnapshot) -> bool {
    snapshot.stale || (snapshot.ticket.is_some() && snapshot.error_reason.is_some())
}

fn last_updated_text(last_updated_ms: Option<u64>, now_ms: u64) -> String {
    last_updated_ms.map_or_else(
        || "never".to_owned(),
        |updated_ms| relative_time(updated_ms, now_ms),
    )
}

/// Formats a successful read time relative to `now_ms`.
pub(crate) fn relative_time(updated_ms: u64, now_ms: u64) -> String {
    let seconds = now_ms.saturating_sub(updated_ms) / 1000;
    if seconds < 60 {
        "just now".to_owned()
    } else if seconds < 3600 {
        format!("{} min ago", seconds / 60)
    } else if seconds < 86_400 {
        format!("{} h ago", seconds / 3600)
    } else {
        format!("{} d ago", seconds / 86_400)
    }
}

pub(crate) fn next_relative_change(updated: u64, now: u64) -> Option<std::time::Duration> {
    let age = now.saturating_sub(updated);
    let unit = match age {
        0..3_600_000 => 60_000,
        3_600_000..86_400_000 => 3_600_000,
        _ => 86_400_000,
    };
    let next = updated.checked_add(age - age % unit)?.checked_add(unit)?;
    Some(std::time::Duration::from_millis(next - now))
}

/// Formats the current wall-clock time in Unix milliseconds.
pub(crate) fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

/// Returns the GitHub issue URL for a binding when its repository slug is valid.
pub(crate) fn ticket_url(binding: &TicketBinding) -> Option<String> {
    valid_github_slug(&binding.repo).then(|| {
        format!(
            "https://github.com/{}/issues/{}",
            binding.repo, binding.number
        )
    })
}

fn valid_github_slug(repo: &str) -> bool {
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    [owner, name].into_iter().all(valid_github_segment)
}

fn valid_github_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

const fn binding_source_label(source: BindingSource) -> &'static str {
    match source {
        BindingSource::Branch => "branch",
        BindingSource::WorkspaceMetadata => "Workspace metadata",
        BindingSource::FirstPrompt => "first prompt",
        BindingSource::GhClaim => "gh claim",
        BindingSource::GhComment => "gh comment",
        BindingSource::GhClose => "gh close",
        BindingSource::Pin => "pin",
    }
}

const fn failure_reason_text(error: TicketError) -> &'static str {
    match error {
        TicketError::GhMissing => "gh not installed",
        TicketError::GhNotSignedIn => "gh not signed in for github.com",
        TicketError::CredentialRejected => "gh credential rejected",
        TicketError::NotFound => "Ticket unavailable",
        TicketError::RateLimited => "GitHub rate limit reached",
        TicketError::Network => "GitHub is unreachable",
    }
}

const fn recovery_step_text(error: TicketError) -> Option<&'static str> {
    match error {
        TicketError::GhMissing => Some("Install gh on the Daemon host"),
        TicketError::GhNotSignedIn => Some("Sign in to gh for github.com"),
        TicketError::CredentialRejected => Some("Sign in to gh again"),
        TicketError::NotFound => Some("Check the Ticket link and your access."),
        TicketError::RateLimited | TicketError::Network => None,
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

/// Animated state for one sidebar Session row (`DESIGN.md` §16.2, §16.7).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SidebarRowMotion {
    height: Tween,
    fade: StepTextFade,
}

impl SidebarRowMotion {
    /// Creates a settled row on the supplied animation clock.
    pub(crate) fn new_at(show_progress: bool, reduce_motion: bool, now: Instant) -> Self {
        Self {
            height: Tween::settled_at(
                sidebar_row_height(show_progress),
                SIDEBAR_ROW_HEIGHT_DURATION,
                reduce_motion,
                now,
            ),
            fade: StepTextFade::new(reduce_motion),
        }
    }

    /// Updates the row height and Step text animation for the current frame.
    pub(crate) fn prepare(
        &mut self,
        show_progress: bool,
        line: Option<&SidebarProgressLine>,
        animate: bool,
        now: Instant,
    ) {
        let reduce_motion = !animate;
        self.height.set_reduce_motion(reduce_motion);
        self.height
            .retarget_at(sidebar_row_height(show_progress), now);
        self.fade.set_reduce_motion(reduce_motion);
        if show_progress {
            self.fade.update(line.map(|line| line.text.as_str()), now);
        }
    }

    /// Returns the current row height at `now`.
    pub(crate) fn height_at(&self, now: Instant) -> f32 {
        self.height.value_at(now)
    }

    /// Returns `true` while either the row height or Step text still animates.
    pub(crate) fn active_at(&self, now: Instant) -> bool {
        self.height.active_at(now) || self.fade.active_at(now)
    }

    /// Returns the Step text crossfade state.
    pub(crate) fn fade(&self) -> &StepTextFade {
        &self.fade
    }
}

const fn sidebar_row_height(show_progress: bool) -> f32 {
    if show_progress {
        SIDEBAR_ROW_HEIGHT_PROGRESS
    } else {
        SIDEBAR_ROW_HEIGHT_SINGLE
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use zaino_protocol::{
        BindingSource, ParentSpec, SessionProgress, SessionStateKind, SessionStep, SpecCounts,
        StepEntry, StepStatus, TicketBinding, TicketData, TicketError, TicketSnapshot, TicketState,
    };

    use super::{
        MAX_PLAN_SEGMENTS, PlanSegments, ProgressView, SIDEBAR_ROW_HEIGHT_DURATION,
        SIDEBAR_ROW_HEIGHT_PROGRESS, SIDEBAR_ROW_HEIGHT_SINGLE, SPEC_TITLE_FLEX_SHRINK,
        STALE_DOT_SIZE, STEP_TEXT_FADE, STEP_TEXT_FLEX_SHRINK, SessionProgressView,
        SessionStateView, SidebarProgressLine, SidebarRowMotion, SidebarTicket, SpecDetailsView,
        StepTextFade, TICKET_TITLE_FLEX_SHRINK, TicketDetailsView, TicketPartView, relative_time,
        ticket_url,
    };
    use crate::theme::colors;

    const NOW_MS: u64 = 1_700_000_000_000;
    const FOURTEEN_MIN_MS: u64 = 14 * 60 * 1_000;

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
    fn step_view_stays_for_running_and_finished_turns() {
        let progress = step(
            2,
            vec![
                entry("Read spec", StepStatus::Done),
                entry("Add a GPUI test", StepStatus::Current),
            ],
        );
        for state in [SessionStateKind::Running, SessionStateKind::Idle] {
            let view = ProgressView::from_session(Some(&progress), state);
            assert!(
                matches!(&view, ProgressView::Step(step) if step.text == "Add a GPUI test"),
                "{state:?} kept its Step"
            );
        }
        let finished = SessionProgressView::from_session(
            Some(&progress),
            SessionStateKind::Idle,
            "Review changes",
            NOW_MS,
            true,
        );
        assert_eq!(finished.sidebar_line().position.as_deref(), Some("2/2"));
        assert_eq!(finished.sidebar_line().text, "Add a GPUI test");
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
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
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
    fn sidebar_line_shows_step_position_and_text_from_the_shared_view() {
        let progress = step(
            3,
            vec![
                entry("Read spec", StepStatus::Done),
                entry("Write tests", StepStatus::Done),
                entry("Add a GPUI test", StepStatus::Current),
                entry("Commit", StepStatus::Rest),
            ],
        );
        let view = ProgressView::from_session(Some(&progress), SessionStateKind::Running);
        assert_eq!(
            SidebarProgressLine::from_view(&view),
            SidebarProgressLine {
                ticket: SidebarTicket::Hidden,
                position: Some("3/4".to_owned()),
                text: "Add a GPUI test".to_owned(),
            }
        );
    }

    #[test]
    fn sidebar_line_without_a_step_shows_only_the_session_state() {
        let cases = [
            (SessionStateKind::NeedsYou, "Needs you"),
            (SessionStateKind::Running, "Running"),
            (SessionStateKind::WaitingForReply, "Waiting for reply"),
            (SessionStateKind::Error, "Error"),
            (SessionStateKind::Idle, "Idle"),
        ];
        for (state, label) in cases {
            let view = ProgressView::from_session(None, state);
            assert_eq!(
                SidebarProgressLine::from_view(&view),
                SidebarProgressLine {
                    ticket: SidebarTicket::Hidden,
                    position: None,
                    text: label.to_owned(),
                }
            );
        }
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
    #[expect(
        clippy::cognitive_complexity,
        reason = "The assertions follow a single animation clock through motion changes"
    )]
    fn sidebar_row_height_and_step_text_animate_and_honor_reduce_motion() {
        let t0 = Instant::now();
        let first = SidebarProgressLine {
            ticket: SidebarTicket::Hidden,
            position: Some("1/2".to_owned()),
            text: "First step".to_owned(),
        };
        let second = SidebarProgressLine {
            ticket: SidebarTicket::Hidden,
            position: Some("2/2".to_owned()),
            text: "Second step".to_owned(),
        };
        let mut row = SidebarRowMotion::new_at(false, false, t0);
        assert!((row.height_at(t0) - SIDEBAR_ROW_HEIGHT_SINGLE).abs() < 1e-4);

        row.prepare(true, Some(&first), true, t0);
        assert_eq!(row.fade().shown(), Some("First step"));
        assert_eq!(row.fade().previous(), None);
        assert!(row.active_at(t0));
        let mid_height = row.height_at(t0 + SIDEBAR_ROW_HEIGHT_DURATION / 2);
        assert!(mid_height > SIDEBAR_ROW_HEIGHT_SINGLE);
        assert!(mid_height < SIDEBAR_ROW_HEIGHT_PROGRESS);
        let t1 = t0 + SIDEBAR_ROW_HEIGHT_DURATION;
        assert!(
            !row.active_at(t1),
            "initial transition settles after 200 ms"
        );
        assert!((row.height_at(t1) - SIDEBAR_ROW_HEIGHT_PROGRESS).abs() < 1e-4);

        row.prepare(true, Some(&second), true, t1);
        assert_eq!(row.fade().shown(), Some("Second step"));
        assert_eq!(row.fade().previous(), Some("First step"));
        assert!(row.fade().active_at(t1));
        let mid_phase = row.fade().phase_at(t1 + STEP_TEXT_FADE / 2);
        assert!(mid_phase > 0.0 && mid_phase < 1.0);

        row.prepare(false, Some(&second), true, t1);
        let mid_down = row.height_at(t1 + SIDEBAR_ROW_HEIGHT_DURATION / 2);
        assert!(mid_down < SIDEBAR_ROW_HEIGHT_PROGRESS);
        assert!(mid_down > SIDEBAR_ROW_HEIGHT_SINGLE);
        assert!(
            (row.height_at(t1 + SIDEBAR_ROW_HEIGHT_DURATION) - SIDEBAR_ROW_HEIGHT_SINGLE).abs()
                < 1e-4
        );

        let mut reduced = SidebarRowMotion::new_at(true, true, t0);
        assert!((reduced.height_at(t0) - SIDEBAR_ROW_HEIGHT_PROGRESS).abs() < 1e-4);
        reduced.prepare(true, Some(&first), false, t0);
        reduced.prepare(true, Some(&second), false, t0);
        assert_eq!(reduced.fade().shown(), Some("Second step"));
        assert!((reduced.fade().phase_at(t0) - 1.0).abs() < 1e-4);
        assert!(!reduced.active_at(t0));
        reduced.prepare(false, None, false, t0);
        assert!((reduced.height_at(t0) - SIDEBAR_ROW_HEIGHT_SINGLE).abs() < 1e-4);
        assert!(!reduced.active_at(t0));
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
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

    fn binding(number: u64, source: BindingSource) -> TicketBinding {
        TicketBinding {
            repo: "octo/project".to_owned(),
            number,
            source,
        }
    }

    fn ticket_data(title: &str, state: TicketState) -> TicketData {
        TicketData {
            title: title.to_owned(),
            state,
            spec: None,
            counts: None,
        }
    }

    fn bound_progress(number: u64, ticket: TicketData) -> SessionProgress {
        SessionProgress {
            binding: Some(binding(number, BindingSource::Branch)),
            github: TicketSnapshot {
                ticket: Some(ticket),
                last_updated_ms: Some(NOW_MS - FOURTEEN_MIN_MS),
                ..TicketSnapshot::default()
            },
            ..SessionProgress::default()
        }
    }

    #[test]
    fn ticket_part_with_parent_spec_shows_spec_number_and_title() {
        let mut ticket = ticket_data("Add a GPUI test", TicketState::Open);
        ticket.spec = Some(ParentSpec {
            number: 28,
            title: "Session Progress".to_owned(),
            counts: SpecCounts {
                closed: 3,
                total: 7,
            },
        });
        let progress = bound_progress(42, ticket);
        let view = TicketPartView::from_session(Some(&progress), "Session title", NOW_MS);
        assert_eq!(
            view,
            TicketPartView::Bound {
                spec_title: Some("Session Progress".to_owned()),
                number: 42,
                title: "Add a GPUI test".to_owned(),
                counts: None,
                closed: false,
                stale: false,
                stale_tooltip: None,
            }
        );
        assert_eq!(
            view.display_text(),
            "Session Progress › #42 Add a GPUI test"
        );
    }

    #[test]
    fn ticket_part_without_spec_shows_number_and_title() {
        let progress = bound_progress(42, ticket_data("Add a GPUI test", TicketState::Open));
        let view = TicketPartView::from_session(Some(&progress), "Session title", NOW_MS);
        assert_eq!(view.display_text(), "#42 Add a GPUI test");
        assert!(view.has_binding());
        assert_eq!(view.number(), Some(42));
    }

    #[test]
    fn ticket_part_for_bound_spec_shows_child_counts() {
        let mut ticket = ticket_data("Session Progress", TicketState::Open);
        ticket.counts = Some(SpecCounts {
            closed: 3,
            total: 7,
        });
        let progress = bound_progress(28, ticket);
        let view = TicketPartView::from_session(Some(&progress), "Session title", NOW_MS);
        assert_eq!(
            view,
            TicketPartView::Bound {
                spec_title: None,
                number: 28,
                title: "Session Progress".to_owned(),
                counts: Some(SpecCounts {
                    closed: 3,
                    total: 7,
                }),
                closed: false,
                stale: false,
                stale_tooltip: None,
            }
        );
        assert_eq!(view.display_text(), "#28 Session Progress · 3/7 done");
    }

    #[test]
    fn ticket_part_closed_ticket_appends_closed() {
        let progress = bound_progress(42, ticket_data("Add a GPUI test", TicketState::Closed));
        let view = TicketPartView::from_session(Some(&progress), "Session title", NOW_MS);
        assert!(matches!(view, TicketPartView::Bound { closed: true, .. }));
        assert_eq!(view.display_text(), "#42 Add a GPUI test · closed");

        let mut ticket = ticket_data("Session Progress", TicketState::Closed);
        ticket.counts = Some(SpecCounts {
            closed: 7,
            total: 7,
        });
        let progress = bound_progress(28, ticket);
        let view = TicketPartView::from_session(Some(&progress), "Session title", NOW_MS);
        assert_eq!(
            view.display_text(),
            "#28 Session Progress · 7/7 done · closed"
        );
    }

    #[test]
    fn ticket_part_without_binding_shows_session_title() {
        let progress = step(1, vec![entry("Read spec", StepStatus::Current)]);
        for progress in [None, Some(&progress)] {
            let view = TicketPartView::from_session(progress, "Review changes", NOW_MS);
            assert_eq!(
                view,
                TicketPartView::SessionTitle("Review changes".to_owned())
            );
            assert_eq!(view.display_text(), "Review changes");
            assert!(!view.has_binding());
            assert_eq!(view.number(), None);
        }
    }

    #[test]
    fn ticket_part_setup_error_without_cached_title_shows_only_number() {
        for error in [
            TicketError::GhMissing,
            TicketError::GhNotSignedIn,
            TicketError::CredentialRejected,
        ] {
            let progress = SessionProgress {
                binding: Some(binding(42, BindingSource::Branch)),
                github: TicketSnapshot {
                    error_reason: Some(error),
                    ..TicketSnapshot::default()
                },
                ..SessionProgress::default()
            };
            let view = TicketPartView::from_session(Some(&progress), "Session title", NOW_MS);
            assert_eq!(
                view,
                TicketPartView::NumberOnly {
                    number: 42,
                    stale: false,
                    stale_tooltip: None,
                }
            );
            assert_eq!(view.display_text(), "#42");
        }
    }

    #[test]
    fn ticket_part_not_found_shows_ticket_unavailable() {
        let progress = SessionProgress {
            binding: Some(binding(42, BindingSource::Branch)),
            github: TicketSnapshot {
                error_reason: Some(TicketError::NotFound),
                ..TicketSnapshot::default()
            },
            ..SessionProgress::default()
        };
        let view = TicketPartView::from_session(Some(&progress), "Session title", NOW_MS);
        assert_eq!(view, TicketPartView::Unavailable { number: 42 });
        assert_eq!(view.display_text(), "#42 · Ticket unavailable");
    }

    #[test]
    fn ticket_part_stale_data_has_warning_tooltip() {
        let mut progress = bound_progress(42, ticket_data("Add a GPUI test", TicketState::Open));
        progress.github.stale = true;
        progress.github.error_reason = Some(TicketError::GhNotSignedIn);
        let view = TicketPartView::from_session(Some(&progress), "Session title", NOW_MS);
        assert_eq!(
            view,
            TicketPartView::Bound {
                spec_title: None,
                number: 42,
                title: "Add a GPUI test".to_owned(),
                counts: None,
                closed: false,
                stale: true,
                stale_tooltip: Some("Last updated 14 min ago".to_owned()),
            }
        );
        assert!((STALE_DOT_SIZE - 4.0).abs() < f32::EPSILON);
    }

    #[test]
    fn sidebar_line_includes_ticket_part_and_step_part() {
        let mut progress = bound_progress(42, ticket_data("Add a GPUI test", TicketState::Open));
        progress.step = step(
            3,
            vec![
                entry("Read spec", StepStatus::Done),
                entry("Write tests", StepStatus::Done),
                entry("Add a GPUI test", StepStatus::Current),
                entry("Commit", StepStatus::Rest),
            ],
        )
        .step;
        let view = SessionProgressView::from_session(
            Some(&progress),
            SessionStateKind::Running,
            "Review changes",
            NOW_MS,
            true,
        );
        assert_eq!(
            view.sidebar_line(),
            SidebarProgressLine {
                ticket: SidebarTicket::Bound {
                    number: 42,
                    stale: false,
                    stale_tooltip: None,
                },
                position: Some("3/4".to_owned()),
                text: "Add a GPUI test".to_owned(),
            }
        );

        let no_binding = SessionProgressView::from_session(
            None,
            SessionStateKind::Idle,
            "Review changes",
            NOW_MS,
            true,
        );
        assert_eq!(no_binding.sidebar_line().ticket, SidebarTicket::Hidden);
    }

    #[test]
    fn truncation_order_is_step_then_spec_then_ticket() {
        const {
            assert!(STEP_TEXT_FLEX_SHRINK > SPEC_TITLE_FLEX_SHRINK);
            assert!(SPEC_TITLE_FLEX_SHRINK > TICKET_TITLE_FLEX_SHRINK);
        }
        assert_eq!(
            relative_time(NOW_MS - FOURTEEN_MIN_MS, NOW_MS),
            "14 min ago"
        );
        assert_eq!(relative_time(NOW_MS - 2 * 3_600_000, NOW_MS), "2 h ago");
        assert_eq!(relative_time(NOW_MS - 3 * 86_400_000, NOW_MS), "3 d ago");
        assert_eq!(relative_time(NOW_MS - 10_000, NOW_MS), "just now");
    }

    #[test]
    fn ticket_details_rows_for_bound_ticket() {
        let mut ticket = ticket_data("Add a GPUI test", TicketState::Open);
        ticket.spec = Some(ParentSpec {
            number: 28,
            title: "Session Progress".to_owned(),
            counts: SpecCounts {
                closed: 3,
                total: 7,
            },
        });
        let mut progress = bound_progress(42, ticket);
        progress.step = step(
            3,
            vec![
                entry("Read spec", StepStatus::Done),
                entry("Write tests", StepStatus::Done),
                entry("Add a GPUI test", StepStatus::Current),
                entry("Commit", StepStatus::Rest),
            ],
        )
        .step;
        let details =
            TicketDetailsView::from_session(Some(&progress), SessionStateKind::Running, NOW_MS)
                .expect("binding expected");
        assert_eq!(details.number, 42);
        assert_eq!(details.header, "#42 Add a GPUI test");
        assert!(!details.unavailable);
        assert_eq!(
            details.spec,
            Some(SpecDetailsView {
                number: 28,
                title: "Session Progress".to_owned(),
                closed: 3,
                total: 7,
            })
        );
        assert_eq!(
            details.spec.as_ref().map(SpecDetailsView::display_text),
            Some("#28 Session Progress · 3/7 done".to_owned())
        );
        assert_eq!(details.state, Some("open"));
        assert_eq!(details.bound_by, "branch");
        assert_eq!(details.step, "3/4 · Add a GPUI test");
        assert_eq!(details.last_updated, "14 min ago");
        assert_eq!(details.failure_reason, None);
        assert_eq!(details.recovery_step, None);
        assert_eq!(
            details.ticket_url.as_deref(),
            Some("https://github.com/octo/project/issues/42")
        );
    }

    #[test]
    fn ticket_url_accepts_valid_and_rejects_invalid_repository_slugs() {
        for repo in [
            "octo/project",
            "Octo-Org/my.repo_name",
            "a/b",
            "owner-1/repo.name-2",
        ] {
            let binding = TicketBinding {
                repo: repo.to_owned(),
                number: 42,
                source: BindingSource::Branch,
            };
            assert_eq!(
                ticket_url(&binding),
                Some(format!("https://github.com/{repo}/issues/42")),
                "expected valid repo {repo}"
            );
        }

        for repo in [
            "",
            "octo",
            "octo/",
            "/project",
            "octo/project/extra",
            "octo/.",
            "octo/..",
            "./project",
            "octo/project?tab=1",
            "octo/project#fragment",
            "octo/pro ject",
            "octo/pro\tject",
            "octo/pro\nject",
            "octo/pröject",
            "octo\\project",
            "octo/project%2f..",
        ] {
            let binding = TicketBinding {
                repo: repo.to_owned(),
                number: 42,
                source: BindingSource::Branch,
            };
            assert_eq!(ticket_url(&binding), None, "expected invalid repo {repo:?}");
        }
    }

    #[test]
    fn ticket_details_rows_for_spec_binding_closed_and_no_plan() {
        let mut ticket = ticket_data("Session Progress", TicketState::Closed);
        ticket.counts = Some(SpecCounts {
            closed: 3,
            total: 7,
        });
        let progress = bound_progress(28, ticket);
        let details =
            TicketDetailsView::from_session(Some(&progress), SessionStateKind::Idle, NOW_MS)
                .expect("binding expected");
        assert_eq!(details.header, "#28 Session Progress");
        assert_eq!(
            details.spec,
            Some(SpecDetailsView {
                number: 28,
                title: "Session Progress".to_owned(),
                closed: 3,
                total: 7,
            })
        );
        assert_eq!(details.state, Some("closed"));
        assert_eq!(details.step, "no plan · Idle");
    }

    #[test]
    fn ticket_details_not_found_shows_unavailable_and_check_link() {
        let progress = SessionProgress {
            binding: Some(binding(42, BindingSource::Branch)),
            github: TicketSnapshot {
                error_reason: Some(TicketError::NotFound),
                ..TicketSnapshot::default()
            },
            ..SessionProgress::default()
        };
        let details =
            TicketDetailsView::from_session(Some(&progress), SessionStateKind::Idle, NOW_MS)
                .expect("binding expected");
        assert_eq!(details.header, "#42 · Ticket unavailable");
        assert!(details.unavailable);
        assert_eq!(details.spec, None);
        assert_eq!(details.state, None);
        assert_eq!(
            details.failure_reason,
            Some("Ticket unavailable".to_owned())
        );
        assert_eq!(
            details.recovery_step,
            Some("Check the Ticket link and your access.".to_owned())
        );
        assert_eq!(details.last_updated, "never");
    }

    #[test]
    fn ticket_details_bound_by_labels_all_sources() {
        let cases = [
            (BindingSource::Branch, "branch"),
            (BindingSource::WorkspaceMetadata, "Workspace metadata"),
            (BindingSource::FirstPrompt, "first prompt"),
            (BindingSource::GhClaim, "gh claim"),
            (BindingSource::GhComment, "gh comment"),
            (BindingSource::GhClose, "gh close"),
            (BindingSource::Pin, "pin"),
        ];
        for (source, label) in cases {
            let progress = SessionProgress {
                binding: Some(binding(42, source)),
                github: TicketSnapshot {
                    ticket: Some(ticket_data("Add a GPUI test", TicketState::Open)),
                    last_updated_ms: Some(NOW_MS),
                    ..TicketSnapshot::default()
                },
                ..SessionProgress::default()
            };
            let details =
                TicketDetailsView::from_session(Some(&progress), SessionStateKind::Idle, NOW_MS)
                    .expect("binding expected");
            assert_eq!(details.bound_by, label);
            assert_eq!(details.state, Some("open"));
        }
    }

    #[test]
    fn ticket_details_failure_reasons_have_one_recovery_step() {
        let cases = [
            (TicketError::GhMissing, "Install gh on the Daemon host"),
            (TicketError::GhNotSignedIn, "Sign in to gh for github.com"),
            (TicketError::CredentialRejected, "Sign in to gh again"),
        ];
        for (error, recovery) in cases {
            let progress = SessionProgress {
                binding: Some(binding(42, BindingSource::Branch)),
                github: TicketSnapshot {
                    ticket: Some(ticket_data("Add a GPUI test", TicketState::Open)),
                    stale: true,
                    error_reason: Some(error),
                    last_updated_ms: Some(NOW_MS - FOURTEEN_MIN_MS),
                },
                ..SessionProgress::default()
            };
            let details =
                TicketDetailsView::from_session(Some(&progress), SessionStateKind::Idle, NOW_MS)
                    .expect("binding expected");
            assert!(details.failure_reason.is_some());
            assert_eq!(details.recovery_step.as_deref(), Some(recovery));
            assert_eq!(details.last_updated, "14 min ago");
        }
    }

    #[test]
    fn ticket_details_require_a_binding() {
        let progress = step(1, vec![entry("Read spec", StepStatus::Current)]);
        assert!(TicketDetailsView::from_session(None, SessionStateKind::Idle, NOW_MS).is_none());
        assert!(
            TicketDetailsView::from_session(Some(&progress), SessionStateKind::Running, NOW_MS)
                .is_none()
        );
    }
}
