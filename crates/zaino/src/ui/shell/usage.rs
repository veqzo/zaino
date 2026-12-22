//! Sidebar, notice, and Lineups table for Daemon Usage limits.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, Hsla, InteractiveElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, rgb, svg,
};
use zaino_protocol::{
    HarnessKind, UsageGetResult, UsageRefreshParams, UsageSnapshot, UsageStatus, UsageWindowDto,
};

use crate::motion::Tween;
use crate::theme::{colors, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::segmented::SlidingHighlight;

use super::ZainoShell;
use super::lineups::Lineups;

mod suggestions;
use suggestions::{LastSwitch, NoticeKey, Suggestion};
const WARNING_PERCENT: f64 = 80.0;
const PERIOD_WIDTHS: [f32; 2] = [42.0; 2];
const USAGE_BAR_DURATION: Duration = Duration::from_millis(320);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Period {
    #[default]
    FiveHours,
    Week,
}

impl Period {
    const ALL: [Self; 2] = [Self::FiveHours, Self::Week];

    const fn seconds(self) -> u32 {
        match self {
            Self::FiveHours => 5 * 3600,
            Self::Week => 7 * 86400,
        }
    }

    const fn id(self) -> &'static str {
        match self {
            Self::FiveHours => "5h",
            Self::Week => "week",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::FiveHours => "5h",
            Self::Week => "Week",
        }
    }

    const fn title(self) -> &'static str {
        match self {
            Self::FiveHours => "5-hour",
            Self::Week => "Weekly",
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::FiveHours => 0,
            Self::Week => 1,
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
    pub(super) supported: bool,
    observed: UsageGetResult,
    period: Period,
    hidden: BTreeSet<HarnessKind>,
    pub(super) pins_open: bool,
    pin_trigger: Option<gpui::FocusHandle>,
    task: Option<gpui::Task<()>>,
    pending: bool,
    refresh: RefreshState,
    suggestion: Option<Suggestion>,
    dismissed: Vec<NoticeKey>,
    last_switch: Option<LastSwitch>,
    period_highlight: Option<SlidingHighlight>,
    bars: BTreeMap<HarnessKind, BarMotion>,
}

struct BarMotion {
    width: Tween,
    tint_progress: Tween,
    from_tint: Hsla,
    to_tint: Hsla,
}

impl BarMotion {
    fn new(ratio: f32, tint: Hsla, reduce_motion: bool, now: Instant) -> Self {
        Self {
            width: Tween::settled_at(ratio, USAGE_BAR_DURATION, reduce_motion, now),
            tint_progress: Tween::settled_at(1.0, USAGE_BAR_DURATION, reduce_motion, now),
            from_tint: tint,
            to_tint: tint,
        }
    }

    fn prepare(&mut self, ratio: f32, tint: Hsla, reduce_motion: bool, now: Instant) {
        self.width.set_reduce_motion(reduce_motion);
        self.tint_progress.set_reduce_motion(reduce_motion);
        self.width.retarget_at(ratio, now);
        if self.to_tint != tint {
            self.from_tint = self.tint_at(now);
            self.to_tint = tint;
            self.tint_progress = Tween::settled_at(0.0, USAGE_BAR_DURATION, reduce_motion, now);
            self.tint_progress.retarget_at(1.0, now);
        }
    }

    fn active_at(&self, now: Instant) -> bool {
        self.width.active_at(now) || self.tint_progress.active_at(now)
    }

    fn width_at(&self, now: Instant) -> f32 {
        self.width.value_at(now)
    }

    fn tint_at(&self, now: Instant) -> Hsla {
        mix_hsla(
            self.from_tint,
            self.to_tint,
            self.tint_progress.value_at(now),
        )
    }
}

fn mix_hsla(from: Hsla, to: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    Hsla {
        h: from.h + (to.h - from.h) * t,
        s: from.s + (to.s - from.s) * t,
        l: from.l + (to.l - from.l) * t,
        a: from.a + (to.a - from.a) * t,
    }
}

impl UsageView {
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
        *self = Self {
            supported,
            period: self.period,
            hidden: std::mem::take(&mut self.hidden),
            ..Self::default()
        };
    }

    fn snapshot(&self, harness: HarnessKind) -> Option<&UsageSnapshot> {
        self.observed.harnesses.get(harness.as_str())
    }

    fn windows(&self, harness: HarnessKind) -> &[UsageWindowDto] {
        self.snapshot(harness).map_or(&[], |entry| &entry.windows)
    }

    fn account(&self, harness: HarnessKind) -> Option<&str> {
        self.snapshot(harness)
            .and_then(|entry| entry.account.as_deref())
            .map(str::trim)
            .filter(|account| !account.is_empty())
    }

    fn is_limited(&self, harness: HarnessKind) -> bool {
        self.snapshot(harness)
            .is_some_and(|entry| entry.status == UsageStatus::Limited)
    }
}

impl ZainoShell {
    pub(super) fn load_usage(&mut self, refresh: Option<HarnessKind>, cx: &mut Context<Self>) {
        if !self.usage.supported {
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
                    usage.observed = observed;
                }
                if std::mem::take(&mut usage.pending) {
                    shell.load_usage(None, cx);
                }
                shell.refresh_suggestion(cx);
                cx.notify();
            }));
        }));
        cx.notify();
    }

    pub(super) fn close_pins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.usage.pins_open = false;
        if let Some(trigger) = &self.usage.pin_trigger {
            window.focus(trigger, cx);
        }
        cx.notify();
    }
    pub(super) fn render_usage_sidebar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        _now: Instant,
    ) -> Option<Div> {
        if !self.usage.supported {
            return None;
        }
        let now = cx.background_executor().now();
        let reduce_motion = cx.reduce_motion();
        let state = &mut self.usage;
        let highlight = state.period_highlight.get_or_insert_with(|| {
            SlidingHighlight::new(&PERIOD_WIDTHS, state.period.index(), reduce_motion)
        });
        highlight.set_reduce_motion(reduce_motion);
        highlight.retarget_at(&PERIOD_WIDTHS, state.period.index(), now);
        if highlight.active_at(now) {
            window.request_animation_frame();
        }
        let span = highlight.span_at(now);
        let highlight = div()
            .absolute()
            .left(unit(span.left))
            .top_0()
            .w(unit(span.width))
            .h(unit(20.0))
            .rounded(unit(7.0))
            .bg(colors::BG_SEGMENT.to_hsla());
        let tabs = Period::ALL
            .into_iter()
            .map(|period| {
                button(period.id(), period.label())
                    .w(unit(42.0))
                    .relative()
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.usage.period = period;
                        cx.notify();
                    }))
            })
            .collect::<Vec<_>>();
        let trigger = state
            .pin_trigger
            .get_or_insert_with(|| cx.focus_handle().tab_stop(true));
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .child(section_label("USAGE"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(unit(4.0))
                    .child(
                        div()
                            .relative()
                            .flex()
                            .rounded(unit(7.0))
                            .bg(colors::BG_RAISED.to_hsla())
                            .child(highlight)
                            .children(tabs),
                    )
                    .child(
                        button("usage-pins", "+")
                            .track_focus(trigger)
                            .w(unit(20.0))
                            .on_click(cx.listener(|shell, _, _, cx| {
                                shell.usage.pins_open = !shell.usage.pins_open;
                                cx.notify();
                            })),
                    ),
            );

        let visible: Vec<HarnessKind> = HarnessKind::ALL
            .into_iter()
            .filter(|harness| !state.hidden.contains(harness))
            .collect();
        let rows = visible
            .into_iter()
            .map(|harness| {
                let value = state
                    .windows(harness)
                    .iter()
                    .filter(|window| window.duration_seconds == Some(state.period.seconds()))
                    .filter_map(|window| window.used_percent)
                    .max_by(f64::total_cmp);
                let percent = percent_label(value, "unknown");
                let tint = bar_color(harness, value);
                let percent_tint = usage_text_color(value);
                let ratio = value.map_or(0.0, percent_ratio);
                let motion = state
                    .bars
                    .entry(harness)
                    .or_insert_with(|| BarMotion::new(ratio, tint, reduce_motion, now));
                motion.prepare(ratio, tint, reduce_motion, now);
                if motion.active_at(now) {
                    window.request_animation_frame();
                }
                let displayed_ratio = motion.width_at(now);
                let displayed_tint = motion.tint_at(now);
                div()
                    .id(format!("usage-harness-{}", harness.as_str()))
                    .debug_selector(|| format!("usage-sidebar-{}-{percent}", harness.as_str()))
                    .tab_stop(true)
                    .keyboard_control()
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .gap(unit(4.0))
                    .p(unit(4.0))
                    .rounded(unit(7.0))
                    .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                    .on_click(cx.listener(|shell, _, window, cx| {
                        shell.activate_sidebar(crate::model::SidebarItem::Lineups, window, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(harness_label(harness))
                            .child(div().text_color(percent_tint.to_hsla()).child(percent)),
                    )
                    .child(
                        div()
                            .h(unit(4.0))
                            .rounded_full()
                            .bg(colors::TRACK.to_hsla())
                            .child(
                                div()
                                    .debug_selector(|| {
                                        format!("usage-sidebar-bar-{}", harness.as_str())
                                    })
                                    .h_full()
                                    .rounded_full()
                                    .w(gpui::relative(displayed_ratio))
                                    .bg(displayed_tint),
                            ),
                    )
            })
            .collect::<Vec<_>>();
        let pins = state.pins_open.then(|| {
            let options = HarnessKind::ALL.into_iter().map(|harness| {
                let mark = if state.hidden.contains(&harness) {
                    " "
                } else {
                    "✓"
                };
                let label = format!("{mark}  {}", harness.display_name());
                button(harness.as_str(), label).on_click(cx.listener(move |shell, _, _, cx| {
                    if !shell.usage.hidden.remove(&harness) {
                        shell.usage.hidden.insert(harness);
                    }
                    cx.notify();
                }))
            });
            crate::ui::components::Popover(
                "usage-entry",
                div()
                    .id("usage-options")
                    .on_mouse_down_out(cx.listener(|shell, _, window, cx| {
                        shell.close_pins(window, cx);
                        cx.stop_propagation();
                    }))
                    .absolute()
                    .right_0()
                    .top(crate::theme::unit(32.))
                    .p(crate::theme::unit(4.))
                    .flex()
                    .flex_col()
                    .children(options),
            )
        });
        Some(
            div()
                .relative()
                .flex_shrink_0()
                .border_t_1()
                .border_color(colors::BORDER_FAINT.to_hsla())
                .p(unit(6.0))
                .flex()
                .flex_col()
                .gap(unit(3.0))
                .text_size(unit(11.0))
                .child(header)
                .children(rows)
                .children(pins),
        )
    }

    pub(super) fn render_usage_table(&self, cx: &mut Context<Self>) -> Option<Div> {
        let usage = &self.usage;
        if !usage.supported {
            return None;
        }
        let refresh = HarnessKind::ALL
            .into_iter()
            .filter(|harness| {
                usage.task.is_none()
                    && usage
                        .snapshot(*harness)
                        .is_some_and(|entry| entry.manual_refresh)
            })
            .map(|harness| {
                button(
                    format!("usage-refresh-{}", harness.as_str()),
                    format!("Refresh {}", harness.display_name()),
                )
                .on_click(cx.listener(move |shell, _, _, cx| shell.load_usage(Some(harness), cx)))
            });
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .child(section_label("USAGE LIMITS"))
            .when(usage.refresh == RefreshState::Running, |row| {
                row.child("Refreshing…")
            })
            .children(refresh);
        let table_header = div()
            .flex()
            .gap(px(10.0))
            .text_color(colors::TEXT_2.to_hsla())
            .child(div().w(px(170.0)).child("Harness"))
            .child(div().flex_1().min_w(px(0.0)).child("5-hour window"))
            .child(div().flex_1().min_w(px(0.0)).child("Weekly window"));
        let rows = HarnessKind::ALL.into_iter().map(|harness| {
            let name = harness_label(harness);
            let account = usage.account(harness).map(str::to_owned);
            let label = div()
                .w(px(170.0))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(name)
                .when_some(account, |label, account| {
                    let selector = format!("usage-table-{}-account-{account}", harness.as_str());
                    let presence_selector = format!("usage-table-{}-account", harness.as_str());
                    label.child(
                        div()
                            .min_w(px(0.0))
                            .debug_selector(move || presence_selector.clone())
                            .child(
                                div()
                                    .truncate()
                                    .font_family(self.fonts.mono.clone())
                                    .text_size(px(10.5))
                                    .text_color(colors::TEXT_2.to_hsla())
                                    .debug_selector(move || selector.clone())
                                    .child(account),
                            ),
                    )
                })
                .when(usage.is_limited(harness), |label| {
                    label.child(
                        div()
                            .text_color(colors::WARNING.to_hsla())
                            .child("Limit reached"),
                    )
                });
            let periods = Period::ALL.map(|period| {
                let mut windows = usage
                    .windows(harness)
                    .iter()
                    .filter(|window| window.duration_seconds == Some(period.seconds()))
                    .peekable();
                let mut cell = div().flex_1().min_w(px(0.0)).flex().flex_col().gap(px(5.0));
                if windows.peek().is_none() {
                    return cell.child(tick_bar(harness, period, None));
                }
                for window in windows {
                    cell = cell.child(tick_bar(harness, period, Some(window)).when(
                        window.label != period.title(),
                        |bar| {
                            bar.child(
                                div()
                                    .debug_selector(|| {
                                        format!(
                                            "usage-label-{}-{}",
                                            window.label,
                                            percent_label(window.used_percent, "unknown")
                                        )
                                    })
                                    .truncate()
                                    .text_color(colors::TEXT_2.to_hsla())
                                    .child(window.label.clone()),
                            )
                        },
                    ));
                }
                cell
            });
            let models = usage
                .windows(harness)
                .iter()
                .filter(|window| window.duration_seconds.is_none())
                .map(|window| {
                    let percent = percent_label(window.used_percent, "—");
                    div()
                        .debug_selector(|| format!("usage-unclassified-{}-{percent}", window.label))
                        .flex()
                        .gap(px(10.0))
                        .child(
                            div()
                                .w(px(170.0))
                                .flex_shrink_0()
                                .text_color(colors::TEXT_2.to_hsla())
                                .child("Window unknown"),
                        )
                        .child(div().flex_1().min_w(px(0.0)).child(window.label.clone()))
                        .child(
                            div()
                                .text_color(bar_color(harness, window.used_percent))
                                .child(percent),
                        )
                });
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .py(px(8.0))
                .border_t_1()
                .border_color(colors::BORDER_FAINT.to_hsla())
                .child(
                    div()
                        .flex()
                        .gap(px(10.0))
                        .items_start()
                        .child(label)
                        .children(periods),
                )
                .children(models)
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .text_size(px(12.0))
                .child(header)
                .when(usage.refresh == RefreshState::Failed, |table| {
                    table.child(
                        div()
                            .text_color(colors::DANGER.to_hsla())
                            .child("Usage refresh failed."),
                    )
                })
                .child(table_header)
                .children(rows),
        )
    }
}

fn section_label(label: &'static str) -> Div {
    div()
        .text_size(unit(10.5))
        .text_color(colors::TEXT_MUTED.to_hsla())
        .child(label)
}

fn button(
    id: impl Into<gpui::SharedString>,
    label: impl Into<gpui::SharedString>,
) -> gpui::Stateful<Div> {
    let id = id.into();
    div()
        .id(id.clone())
        .debug_selector(|| id.to_string())
        .tab_stop(true)
        .keyboard_control()
        .cursor_pointer()
        .flex_shrink_0()
        .h(unit(20.0))
        .px(unit(6.0))
        .rounded(unit(6.0))
        .flex()
        .items_center()
        .justify_center()
        .text_size(unit(11.0))
        .text_color(colors::TEXT.to_hsla())
        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
        .child(label.into())
}

fn harness_label(harness: HarnessKind) -> Div {
    div()
        .flex()
        .items_center()
        .gap(unit(5.0))
        .text_color(colors::TEXT.to_hsla())
        .child(
            svg()
                .path(harness.icon_path())
                .size(unit(11.0))
                .text_color(rgb(harness.identity_rgb())),
        )
        .child(harness.display_name())
}

fn usage_text_color(value: Option<f64>) -> crate::theme::ColorToken {
    match value {
        Some(pct) if pct >= WARNING_PERCENT => colors::WARNING,
        Some(_) => colors::TEXT_2,
        None => colors::TEXT_MUTED,
    }
}

fn bar_color(harness: HarnessKind, value: Option<f64>) -> gpui::Hsla {
    match value {
        Some(pct) if pct >= WARNING_PERCENT => colors::WARNING.to_hsla(),
        Some(_) => rgb(harness.identity_rgb()).into(),
        None => colors::TEXT_MUTED.to_hsla(),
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

#[expect(
    clippy::cast_possible_truncation,
    reason = "a normalized percentage fits in f32"
)]
fn percent_ratio(percent: f64) -> f32 {
    (percent.clamp(0.0, 100.0) / 100.0) as f32
}

fn tick_bar(harness: HarnessKind, period: Period, window: Option<&UsageWindowDto>) -> Div {
    let value = window.and_then(|window| window.used_percent);
    let filled = value
        .map_or(0.0, |percent| percent_ratio(percent) * 24.0)
        .ceil();
    let tint = bar_color(harness, value);
    let ticks = (0_u8..24).map(|tick| {
        div()
            .flex_1()
            .max_w(px(12.0))
            .h(px(12.0))
            .rounded(px(2.0))
            .bg(if f32::from(tick) < filled {
                tint
            } else {
                colors::TRACK_TICK.to_hsla()
            })
    });
    div()
        .debug_selector(|| {
            format!(
                "usage-table-{}-{}-{}",
                harness.as_str(),
                period.id(),
                percent_label(value, "unknown")
            )
        })
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(div().flex_1().flex().gap(px(2.0)).children(ticks))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(tint)
                        .child(percent_label(value, "—")),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::FontFamilies;
    use crate::daemon_client::{DaemonClient as _, MockDaemonClient};
    use gpui::{AppContext as _, TestAppContext};
    use std::sync::Arc;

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
        app.run_until_parked();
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
        app.run_until_parked();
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
