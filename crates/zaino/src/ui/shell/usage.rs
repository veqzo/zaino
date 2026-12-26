//! Sidebar Usage line, pins popover, and Lineups table for Daemon Usage limits.

use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, Entity, InteractiveElement as _, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div,
};
use zaino_protocol::{
    HarnessKind, UsageGetResult, UsageRefreshParams, UsageSnapshot, UsageStatus, UsageWindowDto,
};

use crate::assets::FontFamilies;
use crate::harness_look::harness_look;
use crate::motion::Tween;
use crate::theme::{colors, tabular_figures, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::components::{
    Button, button as shared_button, icon, section_label as shared_section_label, surface,
};

use super::ZainoShell;

pub(super) use suggestions::{QuietSuggestion, render_quiet_suggestion};

pub(super) mod line;
mod rows;
pub(crate) mod suggestions;
pub(super) use line::UsageLineEntry;

use super::lineups::Lineups;
use suggestions::LastSwitch;
const WARNING_PERCENT: f64 = 80.0;
/// Fits `100%` in Figtree with tabular figures at every supported UI scale.
const PERCENT_COLUMN_WIDTH: f32 = 36.0;
const FILL_DURATION: Duration = Duration::from_millis(600);
const USAGE_LINE_13: f32 = 19.5;
const USAGE_LINE_11_5: f32 = 17.0;
const USAGE_LINE_11: f32 = 16.5;
const USAGE_LINE_10_5: f32 = 15.5;
const USAGE_ROW_MIN: f32 = 46.0;
const USAGE_LINE_HEIGHT: f32 = 16.5;
const USAGE_LINE_GAP: f32 = 3.0;
const USAGE_LINE_PADDING: f32 = 4.0;
/// Puts the icons on the same left edge as the Sync and Settings rows.
const USAGE_LINE_INSET: f32 = 12.0;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Period {
    #[default]
    FiveHours,
    Week,
}

impl Period {
    const ALL: [Self; 2] = [Self::FiveHours, Self::Week];

    const fn id(self) -> &'static str {
        match self {
            Self::FiveHours => "5h",
            Self::Week => "week",
        }
    }

    const fn title(self) -> &'static str {
        match self {
            Self::FiveHours => "5-hour",
            Self::Week => "Weekly",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowLength {
    FiveHours,
    Weekly,
    Monthly,
    Unknown,
}

impl WindowLength {
    const fn classify(duration_seconds: Option<u32>) -> Self {
        match duration_seconds {
            // Accept ±60 seconds (299..=301 min for 5h, 10,079..=10,081 min for weekly).
            Some(17_940..=18_060) => Self::FiveHours,
            Some(604_740..=604_860) => Self::Weekly,
            Some(2_419_200..=2_678_400) => Self::Monthly,
            Some(_) | None => Self::Unknown,
        }
    }

    const fn matches_period(self, period: Period) -> bool {
        match (self, period) {
            (Self::FiveHours, Period::FiveHours) | (Self::Weekly, Period::Week) => true,
            (Self::FiveHours, Period::Week)
            | (Self::Weekly, Period::FiveHours)
            | (Self::Monthly | Self::Unknown, _) => false,
        }
    }

    const fn is_extra_row(self) -> bool {
        match self {
            Self::FiveHours | Self::Weekly => false,
            Self::Monthly | Self::Unknown => true,
        }
    }

    const fn row_label(self) -> &'static str {
        match self {
            Self::FiveHours => "5-hour",
            Self::Weekly => "Weekly",
            Self::Monthly => "Monthly",
            Self::Unknown => "Window unknown",
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum RefreshState {
    #[default]
    Idle,
    Running,
    Failed,
}

#[derive(Default)]
pub(super) struct UsageView {
    pub(super) observed: crate::model::shared::Shared<Option<UsageGetResult>>,
    pub(super) pins_open: bool,
    pub(super) pin_selected: usize,
    task: Option<gpui::Task<()>>,
    pending: bool,
    refresh: RefreshState,
    last_switch: Option<LastSwitch>,
    #[cfg(test)]
    frozen_fill: Option<f32>,
}

impl UsageView {
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(super) fn freeze_fill_for_screenshot(&mut self, progress: Option<f32>) {
        self.frozen_fill = progress;
    }

    pub(super) fn lineup_selected(&mut self, active: Option<&str>) {
        if self
            .last_switch
            .as_ref()
            .is_some_and(|last| Some(last.to.as_str()) != active)
        {
            self.last_switch = None;
        }
    }

    pub(super) fn set_supported(&mut self, supported: bool) {
        self.observed
            .replace(supported.then(UsageGetResult::default));
        *self = Self {
            observed: std::mem::take(&mut self.observed),
            ..Self::default()
        };
    }

    fn snapshot(&self, harness: HarnessKind) -> Option<&UsageSnapshot> {
        self.observed.as_ref()?.harnesses.get(harness.as_str())
    }
}

pub(super) fn sidebar_height_design(entries: usize) -> f32 {
    let rows = entries.div_ceil(2).max(1);
    let rows = f32::from(u16::try_from(rows).unwrap_or(u16::MAX));
    USAGE_LINE_PADDING * 2.0 + USAGE_LINE_HEIGHT * rows + USAGE_LINE_GAP * (rows - 1.0)
}

pub(super) fn table_height_design(usage: &UsageView) -> Option<f32> {
    let observed = usage.observed.as_ref()?;
    let refreshing = usage.refresh == RefreshState::Running;
    let failed = usage.refresh == RefreshState::Failed;
    let has_buttons = usage.task.is_none()
        && HarnessKind::ALL.into_iter().any(|harness| {
            observed
                .harnesses
                .get(harness.as_str())
                .is_some_and(|snapshot| snapshot.manual_refresh)
        });
    let actions = if has_buttons {
        30.0
    } else if refreshing {
        18.0
    } else {
        0.0
    };
    let header = 6.0 + USAGE_LINE_10_5.max(actions);
    let mut card_inner = 32.0;
    if failed {
        card_inner += 31.5;
    }
    for harness in HarnessKind::ALL {
        let snapshot = observed.harnesses.get(harness.as_str());
        let label = USAGE_LINE_13
            + if snapshot
                .and_then(|entry| entry.account.as_deref())
                .map(str::trim)
                .is_some_and(|account| !account.is_empty())
            {
                USAGE_LINE_10_5
            } else {
                0.0
            }
            + if snapshot.is_some_and(|entry| {
                entry.status == UsageStatus::Limited
                    || entry.status == UsageStatus::Unsupported
                    || entry.stale
            }) {
                USAGE_LINE_11
            } else {
                0.0
            };
        let mut max_cell = 0.0_f32;
        for period in Period::ALL {
            let windows: Vec<&UsageWindowDto> = snapshot.map_or_else(Vec::new, |entry| {
                entry
                    .windows
                    .iter()
                    .filter(|window| {
                        WindowLength::classify(window.duration_seconds).matches_period(period)
                    })
                    .collect()
            });
            let cell = if windows.is_empty() {
                USAGE_LINE_13
            } else {
                let mut height = 0.0_f32;
                for (index, window) in windows.into_iter().enumerate() {
                    if index > 0 {
                        height += 5.0;
                    }
                    height += USAGE_LINE_13;
                    if window.label != period.title() {
                        height += 4.0 + USAGE_LINE_11_5;
                    }
                }
                height
            };
            max_cell = max_cell.max(cell);
        }
        let models = snapshot.map_or(0.0, |entry| {
            let count = entry
                .windows
                .iter()
                .filter(|window| WindowLength::classify(window.duration_seconds).is_extra_row())
                .count();
            f32::from(u16::try_from(count).unwrap_or(u16::MAX)) * (5.0 + USAGE_LINE_13)
        });
        let row = (label.max(max_cell) + models).max(USAGE_ROW_MIN);
        card_inner += row;
    }
    Some(header + 12.0 + 6.0 + card_inner)
}

#[derive(Clone, PartialEq)]
pub(super) struct UsageSidebarSnapshot {
    observed: Arc<Option<UsageGetResult>>,
    pins: Option<Vec<String>>,
    pins_open: bool,
    pin_selected: usize,
    now_epoch_seconds: u64,
    reduce_motion: bool,
}

fn observed_ref(observed: &Arc<Option<UsageGetResult>>) -> Option<&UsageGetResult> {
    match &**observed {
        Some(value) => Some(value),
        None => None,
    }
}

pub(super) struct UsageSidebar {
    shell: WeakEntity<ZainoShell>,
    snapshot: Option<UsageSidebarSnapshot>,
    pin_trigger: gpui::FocusHandle,
    popover_focus: gpui::FocusHandle,
    model: Option<Subscription>,
}

pub(super) fn sidebar_snapshot_from(
    shell: &ZainoShell,
    reduce_motion: bool,
    pins: Option<Vec<String>>,
    now_epoch_seconds: u64,
) -> UsageSidebarSnapshot {
    UsageSidebarSnapshot {
        observed: shell.usage.observed.arc(),
        pins,
        pins_open: shell.usage.pins_open,
        pin_selected: shell.usage.pin_selected,
        now_epoch_seconds,
        reduce_motion,
    }
}

impl UsageSidebar {
    pub(super) fn new(
        shell: &Entity<ZainoShell>,
        pin_trigger: gpui::FocusHandle,
        popover_focus: gpui::FocusHandle,
    ) -> Self {
        Self {
            shell: shell.downgrade(),
            snapshot: None,
            pin_trigger,
            popover_focus,
            model: None,
        }
    }

    pub(super) fn attach(
        &mut self,
        model: &Entity<Arc<Option<UsageSidebarSnapshot>>>,
        cx: &mut Context<Self>,
    ) {
        self.model = Some(cx.observe(model, |view, model, cx| {
            if let Some(snapshot) = model.read(cx).as_ref().clone() {
                view.set_snapshot(snapshot, cx);
            }
        }));
        if let Some(snapshot) = model.read(cx).as_ref().clone() {
            self.set_snapshot(snapshot, cx);
        }
    }

    fn set_snapshot(&mut self, snapshot: UsageSidebarSnapshot, cx: &mut Context<Self>) {
        if self.snapshot.as_ref() != Some(&snapshot) {
            self.snapshot = Some(snapshot);
            cx.notify();
        }
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct UsageTableSnapshot {
    observed: Arc<Option<UsageGetResult>>,
    refresh: RefreshState,
    task_busy: bool,
    reduce_motion: bool,
    visible: bool,
    #[cfg(test)]
    frozen_fill: Option<f32>,
}

pub(super) struct UsageTable {
    shell: WeakEntity<ZainoShell>,
    fonts: FontFamilies,
    snapshot: Option<UsageTableSnapshot>,
    fill: Option<Tween>,
    model: Option<Subscription>,
}

pub(super) fn table_snapshot_from(shell: &ZainoShell, reduce_motion: bool) -> UsageTableSnapshot {
    UsageTableSnapshot {
        observed: shell.usage.observed.arc(),
        refresh: shell.usage.refresh,
        task_busy: shell.usage.task.is_some(),
        reduce_motion,
        visible: shell.state.route == crate::model::NavRoute::Lineups,
        #[cfg(test)]
        frozen_fill: shell.usage.frozen_fill,
    }
}

impl UsageTable {
    pub(super) fn new(shell: &Entity<ZainoShell>, fonts: FontFamilies) -> Self {
        Self {
            shell: shell.downgrade(),
            fonts,
            snapshot: None,
            fill: None,
            model: None,
        }
    }

    pub(super) fn attach(
        &mut self,
        model: &Entity<Arc<Option<UsageTableSnapshot>>>,
        cx: &mut Context<Self>,
    ) {
        self.model = Some(cx.observe(model, |view, model, cx| {
            if let Some(snapshot) = model.read(cx).as_ref().clone() {
                view.set_snapshot(snapshot, cx);
            }
        }));
        if let Some(snapshot) = model.read(cx).as_ref().clone() {
            self.set_snapshot(snapshot, cx);
        }
    }

    fn set_snapshot(&mut self, snapshot: UsageTableSnapshot, cx: &mut Context<Self>) {
        let was_visible = self.snapshot.as_ref().is_some_and(|old| old.visible);
        let opened = snapshot.visible && !was_visible;
        if self.snapshot.as_ref() == Some(&snapshot) {
            return;
        }
        let reduce_motion = snapshot.reduce_motion;
        self.snapshot = Some(snapshot);
        if opened {
            let now = cx.background_executor().now();
            if let Some(fill) = self.fill.as_mut().filter(|fill| fill.active_at(now)) {
                fill.set_reduce_motion(reduce_motion);
                fill.retarget_at(1.0, now);
            } else {
                let mut fill = Tween::settled(0.0, FILL_DURATION, reduce_motion);
                fill.retarget_at(1.0, now);
                self.fill = Some(fill);
            }
        }
        cx.notify();
    }
}

impl ZainoShell {
    pub(super) fn load_usage(&mut self, refresh: Option<HarnessKind>, cx: &mut Context<Self>) {
        if self.usage.observed.is_none() {
            return;
        }
        if self.usage.task.is_some() {
            self.usage.pending = true;
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        if refresh.is_some() {
            self.usage.refresh = RefreshState::Running;
        }
        let request = self.tokio_rt.spawn(async move {
            if let Some(harness) = refresh {
                client.usage_refresh(UsageRefreshParams { harness }).await
            } else {
                client.usage_get().await
            }
        });
        self.usage.task = Some(cx.spawn(async move |entity, cx| {
            let response = request.await.ok().and_then(Result::ok);
            drop(entity.update(cx, |shell, cx| {
                let usage = &mut shell.usage;
                usage.task = None;
                if usage.refresh == RefreshState::Running {
                    usage.refresh = if response.is_some() {
                        RefreshState::Idle
                    } else {
                        RefreshState::Failed
                    };
                }
                if let Some(observed) = response {
                    usage.observed.replace(Some(observed));
                }
                if std::mem::take(&mut usage.pending) {
                    shell.load_usage(None, cx);
                }
                cx.notify();
            }));
        }));
        if refresh.is_some() {
            cx.notify();
        }
    }

    pub(super) fn open_pins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.usage.pins_open = true;
        self.usage.pin_selected = 0;
        window.focus(&self.usage_popover_focus, cx);
        cx.notify();
    }

    pub(super) fn close_pins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.usage.pins_open = false;
        window.focus(&self.usage_pin_trigger, cx);
        cx.notify();
    }

    pub(super) fn toggle_pins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.usage.pins_open {
            self.close_pins(window, cx);
        } else {
            self.open_pins(window, cx);
        }
    }

    pub(super) fn handle_pins_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.usage.pins_open {
            return false;
        }
        match key {
            "escape" => self.close_pins(window, cx),
            "up" => {
                let last = HarnessKind::ALL.len() - 1;
                self.usage.pin_selected = self.usage.pin_selected.checked_sub(1).unwrap_or(last);
                cx.notify();
            }
            "down" => {
                self.usage.pin_selected = (self.usage.pin_selected + 1) % HarnessKind::ALL.len();
                cx.notify();
            }
            "enter" | "space" => {
                let index = self.usage.pin_selected.min(HarnessKind::ALL.len() - 1);
                self.usage.pin_selected = index;
                let harness = HarnessKind::ALL[index];
                self.toggle_usage_pin(harness, cx);
            }
            _ => return false,
        }
        true
    }

    pub(super) fn toggle_usage_pin(&mut self, harness: HarnessKind, cx: &mut Context<Self>) {
        let observed = self.usage.observed.as_ref();
        let pins = self.settings_page.read(cx).usage_pins();
        let next = line::toggled_pins(observed, pins.as_deref(), harness);
        self.settings_page
            .update(cx, |page, cx| page.set_usage_pins(next, cx));
        cx.notify();
    }
}

impl Render for UsageSidebar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::UsageSidebar);
        let Some(snapshot) = self.snapshot.clone() else {
            return div();
        };
        let Some(observed) = observed_ref(&snapshot.observed) else {
            return div();
        };
        let entries = line::line_entries(Some(observed), snapshot.pins.as_deref());
        let line = div()
            .id("usage-line")
            .debug_selector(|| "usage-line".into())
            .track_focus(&self.pin_trigger)
            .tab_stop(true)
            .keyboard_control()
            .cursor_pointer()
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .gap(unit(USAGE_LINE_GAP))
            .pl(unit(USAGE_LINE_INSET))
            .pr(unit(USAGE_LINE_PADDING))
            .text_size(unit(11.0))
            .whitespace_nowrap()
            .rounded(unit(7.0))
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(shell) = this.shell.upgrade() {
                    shell.update(cx, |shell, cx| shell.toggle_pins(window, cx));
                }
            }))
            .children(UsageSidebar::entry_rows(&entries));
        div()
            .debug_selector(|| "usage-sidebar".into())
            .relative()
            .size_full()
            .child(line)
            .children(
                snapshot
                    .pins_open
                    .then(|| self.pins_popover(&snapshot, observed, cx)),
            )
    }
}

impl Render for UsageTable {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::UsageTable);
        let Some(snapshot) = self.snapshot.clone() else {
            return div();
        };
        let Some(observed) = observed_ref(&snapshot.observed) else {
            return div();
        };
        let reduce_motion = snapshot.reduce_motion;
        let now = cx.background_executor().now();
        #[cfg(test)]
        let frozen_fill = snapshot.frozen_fill;
        let progress = {
            let fill = self
                .fill
                .get_or_insert_with(|| Tween::settled(1.0, FILL_DURATION, reduce_motion));
            fill.set_reduce_motion(reduce_motion);
            if fill.active_at(now) && window.is_visible() {
                crate::ui::next_motion_frame(window);
            }
            #[cfg(test)]
            {
                frozen_fill.unwrap_or_else(|| fill.value_at(now))
            }
            #[cfg(not(test))]
            {
                fill.value_at(now)
            }
        };
        let refresh_harnesses: Vec<HarnessKind> = HarnessKind::ALL
            .into_iter()
            .filter(|harness| {
                !snapshot.task_busy
                    && observed
                        .harnesses
                        .get(harness.as_str())
                        .is_some_and(|entry| entry.manual_refresh)
            })
            .collect();
        let refreshing = snapshot.refresh == RefreshState::Running;
        let failed = snapshot.refresh == RefreshState::Failed;

        let mut actions = div().flex().items_center().gap(unit(8.0));
        if refreshing {
            actions = actions.child(
                div()
                    .text_size(unit(12.0))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child("Refreshing…"),
            );
        }
        for harness in refresh_harnesses {
            let selector = format!("usage-refresh-{}", harness.as_str());
            let shell = self.shell.clone();
            actions = actions.child(
                shared_button(selector.clone(), Button::Bordered, true, window, cx)
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if let Some(shell) = shell.upgrade() {
                            shell.update(cx, |shell, cx| {
                                shell.load_usage(Some(harness), cx);
                            });
                        }
                    }))
                    .child(format!("Refresh {}", harness.display_name())),
            );
        }
        let header = div()
            .debug_selector(|| "usage-limits-header".into())
            .pt(unit(6.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(unit(8.0))
            .child(
                div()
                    .debug_selector(|| "usage-limits-label".into())
                    .child(shared_section_label("USAGE LIMITS")),
            )
            .child(actions);

        let table_header = div()
            .debug_selector(|| "usage-table-header".into())
            .flex()
            .items_center()
            .gap(unit(20.0))
            .h(unit(32.0))
            .text_size(unit(11.5))
            .text_color(colors::TEXT_MUTED.to_hsla())
            .child(div().w(unit(170.0)).flex_none().child("Harness"))
            .child(div().flex_1().min_w(unit(0.0)).child("5-hour window"))
            .child(div().flex_1().min_w(unit(0.0)).child("Weekly window"));

        let rows = HarnessKind::ALL
            .into_iter()
            .map(|harness| self.harness_row(harness, observed, progress));

        let mut card = surface()
            .debug_selector(|| "usage-limits-card".into())
            .px(unit(16.0))
            .py(unit(2.0))
            .flex()
            .flex_col()
            .text_size(unit(13.0))
            .text_color(colors::TEXT.to_hsla());
        if failed {
            card = card.child(
                div()
                    .py(unit(6.0))
                    .text_color(colors::DANGER.to_hsla())
                    .child("Usage refresh failed."),
            );
        }
        card = card.child(table_header).children(rows);
        div()
            .debug_selector(|| "usage-table".into())
            .size_full()
            .flex()
            .flex_col()
            .gap(unit(12.0))
            .child(header)
            .child(card)
    }
}

fn usage_text_color(value: Option<f64>) -> crate::theme::ColorToken {
    match value {
        Some(pct) if pct >= WARNING_PERCENT => colors::WARNING,
        Some(_) => colors::TEXT_2,
        None => colors::TEXT_MUTED,
    }
}

#[cfg(test)]
mod sidebar_color_tests {
    use super::usage_text_color;
    use crate::theme::colors;

    #[test]
    fn usage_numbers_warn_at_eighty_percent_and_mute_unknown() {
        assert_eq!(usage_text_color(None), colors::TEXT_MUTED);
        assert_eq!(usage_text_color(Some(79.9)), colors::TEXT_2);
        assert_eq!(usage_text_color(Some(80.0)), colors::WARNING);
        assert_eq!(usage_text_color(Some(100.0)), colors::WARNING);
    }
}

fn percent_label(value: Option<f64>, unknown: &str) -> String {
    value.map_or_else(|| unknown.to_owned(), |value| format!("{value:.0}%"))
}

fn tick_bar(
    harness: HarnessKind,
    period: Period,
    window: Option<&UsageWindowDto>,
    progress: f32,
) -> Div {
    let value = window.and_then(|window| window.used_percent);
    let target = percent_label(value, "unknown");
    let displayed = fill_label(value, progress, "—");
    let filled = filled_ticks(value, progress);
    let tint = table_tick_color(harness, value);
    let root_selector = format!(
        "usage-table-{}-{}-{}",
        harness.as_str(),
        period.id(),
        target
    );
    let ticks_selector = format!(
        "usage-ticks-{}-{}-{}",
        harness.as_str(),
        period.id(),
        filled
    );
    let fill_selector = format!(
        "usage-fill-{}-{}-{}",
        harness.as_str(),
        period.id(),
        displayed
    );
    let value_color = if value.is_some() {
        colors::TEXT.to_hsla()
    } else {
        colors::TEXT_MUTED.to_hsla()
    };
    let ticks = (0_u8..24).map(|tick| {
        div()
            .flex_1()
            .max_w(unit(12.0))
            .h(unit(12.0))
            .rounded(unit(2.0))
            .bg(if usize::from(tick) < filled {
                tint
            } else {
                colors::TRACK_TICK.to_hsla()
            })
    });
    div()
        .debug_selector(move || root_selector.clone())
        .flex()
        .flex_col()
        .gap(unit(4.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(unit(10.0))
                .child(
                    div()
                        .debug_selector(move || ticks_selector.clone())
                        .flex_1()
                        .flex()
                        .gap(unit(2.0))
                        .children(ticks),
                )
                .child(
                    div()
                        .debug_selector(move || fill_selector.clone())
                        .flex_none()
                        .w(unit(PERCENT_COLUMN_WIDTH))
                        .whitespace_nowrap()
                        .text_right()
                        .text_color(value_color)
                        .font_features(tabular_figures())
                        .child(displayed),
                ),
        )
}

fn table_tick_color(harness: HarnessKind, value: Option<f64>) -> gpui::Hsla {
    match value {
        Some(pct) if pct >= WARNING_PERCENT => colors::WARNING.to_hsla(),
        Some(_) => harness_look(harness).usage_tint.to_hsla(),
        None => colors::TEXT_MUTED.to_hsla(),
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "24 ticks fit in usize and the fraction is clamped"
)]
fn filled_ticks(percent: Option<f64>, progress: f32) -> usize {
    let Some(percent) = percent else {
        return 0;
    };
    let filled = (percent.clamp(0.0, 100.0) / 100.0 * 24.0 * f64::from(progress.clamp(0.0, 1.0)))
        .round() as usize;
    filled.min(24)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the displayed percentage is clamped to 0..=100"
)]
fn filled_percent(percent: Option<f64>, progress: f32) -> Option<u32> {
    percent
        .map(|value| (value.clamp(0.0, 100.0) * f64::from(progress.clamp(0.0, 1.0))).round() as u32)
}

fn fill_label(percent: Option<f64>, progress: f32, unknown: &str) -> String {
    filled_percent(percent, progress)
        .map_or_else(|| unknown.to_owned(), |value| format!("{value}%"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::FontFamilies;
    use crate::daemon_client::{DaemonClient as _, MockDaemonClient};
    use gpui::{AppContext as _, TestAppContext};
    use std::sync::Arc;

    #[test]
    fn window_length_accepts_one_minute_tolerance_and_never_guesses_unknown() {
        assert_eq!(
            WindowLength::classify(Some(299 * 60)),
            WindowLength::FiveHours
        );
        assert_eq!(
            WindowLength::classify(Some(300 * 60)),
            WindowLength::FiveHours
        );
        assert_eq!(
            WindowLength::classify(Some(301 * 60)),
            WindowLength::FiveHours
        );
        assert_eq!(
            WindowLength::classify(Some(302 * 60)),
            WindowLength::Unknown
        );
        assert_eq!(
            WindowLength::classify(Some(10_079 * 60)),
            WindowLength::Weekly
        );
        assert_eq!(
            WindowLength::classify(Some(10_080 * 60)),
            WindowLength::Weekly
        );
        assert_eq!(
            WindowLength::classify(Some(10_081 * 60)),
            WindowLength::Weekly
        );
        assert_eq!(
            WindowLength::classify(Some(30 * 86_400)),
            WindowLength::Monthly
        );
        assert_eq!(WindowLength::classify(None), WindowLength::Unknown);
        assert_eq!(WindowLength::Monthly.row_label(), "Monthly");
        assert_eq!(WindowLength::Unknown.row_label(), "Window unknown");
        assert!(WindowLength::Monthly.is_extra_row());
        assert!(WindowLength::Unknown.is_extra_row());
        assert!(!WindowLength::FiveHours.is_extra_row());
    }

    #[test]
    fn usage_fill_starts_at_zero_and_reaches_the_target() {
        assert_eq!(filled_percent(Some(86.0), 0.0), Some(0));
        assert_eq!(filled_percent(Some(86.0), 1.0), Some(86));
        assert_eq!(filled_percent(None, 0.5), None);
        assert_eq!(filled_ticks(Some(86.0), 0.0), 0);
        assert_eq!(filled_ticks(Some(86.0), 1.0), 21);
        assert_eq!(filled_ticks(None, 0.5), 0);
        assert_eq!(fill_label(Some(86.0), 0.5, "—"), "43%");
        assert_eq!(fill_label(None, 0.5, "—"), "—");
    }

    #[gpui::test]
    async fn failed_usage_get_keeps_last_observation(app: &mut TestAppContext) {
        assert_failed_usage_keeps_last_observation(app, None).await;
    }

    #[gpui::test]
    async fn failed_usage_refresh_keeps_last_observation(app: &mut TestAppContext) {
        assert_failed_usage_keeps_last_observation(app, Some(HarnessKind::DEFAULT)).await;
    }

    async fn assert_failed_usage_keeps_last_observation(
        app: &mut TestAppContext,
        refresh: Option<HarnessKind>,
    ) {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
        );
        let client = Arc::new(MockDaemonClient::new());
        let harness = HarnessKind::DEFAULT;
        let observed_at = Some(1_893_553_445_000);
        client.set_usage(UsageGetResult {
            harnesses: [(
                harness.as_str().into(),
                zaino_protocol::UsageSnapshot {
                    observed_at_epoch_ms: observed_at,
                    ..Default::default()
                },
            )]
            .into(),
        });
        let mut init = client.initialize().await.unwrap();
        init.capabilities.usage = true;
        let shell = app.new(|cx| {
            ZainoShell::new_with_client(
                runtime.clone(),
                FontFamilies {
                    ui: ".SystemUIFont".into(),
                    mono: ".SystemUIFont".into(),
                },
                client.clone(),
                init,
                cx,
            )
        });
        // Complete the startup request before injecting an RPC failure.
        runtime.block_on(tokio::task::yield_now());
        app.run_until_parked_with_frame();
        app.update(|cx| {
            assert!(shell.read(cx).usage.task.is_none());
            assert_eq!(
                shell
                    .read(cx)
                    .usage
                    .snapshot(harness)
                    .and_then(|entry| entry.observed_at_epoch_ms),
                observed_at
            );
        });
        client.set_usage_failure(true);
        shell.update(app, |shell, cx| shell.load_usage(refresh, cx));
        runtime.block_on(tokio::task::yield_now());
        app.run_until_parked_with_frame();
        app.update(|cx| {
            let usage = &shell.read(cx).usage;
            assert!(usage.task.is_none());
            assert_eq!(
                usage
                    .snapshot(harness)
                    .and_then(|entry| entry.observed_at_epoch_ms),
                observed_at,
                "lost the previous observation after a failed Usage request"
            );
            if refresh.is_some() {
                assert!(usage.refresh == RefreshState::Failed);
            }
        });
    }
}
