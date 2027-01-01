use super::*;

impl UsageSidebar {
    pub(super) fn entry_rows(entries: &[UsageLineEntry]) -> Vec<Div> {
        entries
            .chunks(2)
            .map(|pair| {
                div()
                    .flex()
                    .items_center()
                    .gap(unit(10.0))
                    .children(pair.iter().copied().map(UsageSidebar::entry_view))
            })
            .collect()
    }

    fn entry_view(entry: UsageLineEntry) -> Div {
        let harness = entry.harness;
        let look = harness_look(harness);
        let five = line::value_label(entry.five_hour);
        let weekly = line::value_label(entry.weekly);
        let entry_selector = format!("usage-entry-{}", harness.as_str());
        let icon_selector = format!("usage-icon-{}", harness.as_str());
        let five_selector = format!("usage-line-{}-5h-{five}", harness.as_str());
        let week_selector = format!("usage-line-{}-week-{weekly}", harness.as_str());
        div()
            .debug_selector(move || entry_selector.clone())
            .flex()
            .flex_none()
            .items_center()
            .gap(unit(3.0))
            .child(
                div()
                    .debug_selector(move || icon_selector.clone())
                    .flex()
                    .items_center()
                    .child(icon(look.icon, look.icon_color).size(unit(11.0))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(unit(2.0))
                    .child(
                        div()
                            .debug_selector(move || five_selector.clone())
                            .font_features(tabular_figures())
                            .text_color(usage_text_color(entry.five_hour).to_hsla())
                            .child(five),
                    )
                    .child(div().text_color(colors::TEXT_MUTED.to_hsla()).child("5h")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(unit(2.0))
                    .child(
                        div()
                            .debug_selector(move || week_selector.clone())
                            .font_features(tabular_figures())
                            .text_color(usage_text_color(entry.weekly).to_hsla())
                            .child(weekly),
                    )
                    .child(div().text_color(colors::TEXT_MUTED.to_hsla()).child("wk")),
            )
    }

    pub(super) fn pins_popover(
        &self,
        snapshot: &UsageSidebarSnapshot,
        observed: &UsageGetResult,
        cx: &mut Context<Self>,
    ) -> gpui::Deferred {
        let options: Vec<_> = HarnessKind::ALL
            .into_iter()
            .enumerate()
            .map(|(index, harness)| self.pin_row(snapshot, observed, harness, index, cx))
            .collect();
        let close_shell = self.shell.clone();
        let card = div()
            .id("usage-popover")
            .debug_selector(|| "usage-popover".into())
            .track_focus(&self.popover_focus)
            .absolute()
            .left_0()
            .bottom_full()
            .mb(unit(4.0))
            .w(unit(292.0))
            .p(unit(5.0))
            .flex()
            .flex_col()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(move |_, _, window, cx| {
                if let Some(shell) = close_shell.upgrade() {
                    shell.update(cx, |shell, cx| {
                        shell.close_pins(window, cx);
                        cx.stop_propagation();
                    });
                }
            }))
            .children(options);
        crate::ui::layers::Layer::Popover.raise(crate::ui::components::Popover("usage-entry", card))
    }

    fn pin_row(
        &self,
        snapshot: &UsageSidebarSnapshot,
        observed: &UsageGetResult,
        harness: HarnessKind,
        index: usize,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let look = harness_look(harness);
        let entry = line::entry_for(Some(observed), harness);
        let entry_snapshot = observed.harnesses.get(harness.as_str());
        let checked = line::is_pinned(Some(observed), snapshot.pins.as_deref(), harness);
        let five = line::value_label(entry.five_hour);
        let weekly = line::value_label(entry.weekly);
        let five_reset_epoch = line::window_reset(entry_snapshot, WindowLength::FiveHours);
        let week_reset_epoch = line::window_reset(entry_snapshot, WindowLength::Weekly);
        let knows_a_reset = five_reset_epoch.is_some() || week_reset_epoch.is_some();
        let five_reset = line::reset_label(five_reset_epoch, snapshot.now_epoch_seconds);
        let week_reset = line::reset_label(week_reset_epoch, snapshot.now_epoch_seconds);
        let row_selector = harness.as_str().to_owned();
        let check_selector = format!(
            "usage-pin-{}-{}",
            harness.as_str(),
            if checked { "checked" } else { "unchecked" }
        );
        let icon_selector = format!("usage-popover-icon-{}", harness.as_str());
        let five_selector = format!("usage-popover-{}-5h-{five}", harness.as_str());
        let week_selector = format!("usage-popover-{}-week-{weekly}", harness.as_str());
        let reset_five_selector = format!("usage-reset-{}-5h", harness.as_str());
        let reset_week_selector = format!("usage-reset-{}-week", harness.as_str());
        let selected = snapshot.pin_selected == index;
        let shell = self.shell.clone();
        div()
            .id(row_selector.clone())
            .debug_selector(move || row_selector.clone())
            .flex()
            .flex_col()
            .justify_center()
            .gap(unit(2.0))
            .min_h(unit(44.0))
            .px(unit(5.0))
            .py(unit(3.0))
            .rounded(unit(8.0))
            .cursor_pointer()
            .bg(if selected {
                colors::BG_HOVER
            } else {
                colors::TRANSPARENT
            }
            .to_hsla())
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
            .on_click(cx.listener(move |_, _, _, cx| {
                if let Some(shell) = shell.upgrade() {
                    shell.update(cx, |shell, cx| {
                        shell.usage.pin_selected = index;
                        shell.toggle_usage_pin(harness, cx);
                    });
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(unit(5.0))
                    .child(
                        div()
                            .debug_selector(move || check_selector.clone())
                            .w(unit(12.0))
                            .flex_none()
                            .text_size(unit(12.0))
                            .text_color(colors::TEXT.to_hsla())
                            .child(if checked { "✓" } else { "" }),
                    )
                    .child(
                        div()
                            .debug_selector(move || icon_selector.clone())
                            .flex()
                            .items_center()
                            .child(icon(look.icon, look.icon_color).size(unit(11.0))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(unit(0.0))
                            .truncate()
                            .text_size(unit(12.5))
                            .text_color(colors::TEXT.to_hsla())
                            .child(harness.display_name()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(unit(2.0))
                            .text_size(unit(11.0))
                            .child(
                                div()
                                    .debug_selector(move || five_selector.clone())
                                    .font_features(tabular_figures())
                                    .text_color(usage_text_color(entry.five_hour).to_hsla())
                                    .child(five),
                            )
                            .child(div().text_color(colors::TEXT_MUTED.to_hsla()).child("5h")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(unit(2.0))
                            .text_size(unit(11.0))
                            .child(
                                div()
                                    .debug_selector(move || week_selector.clone())
                                    .font_features(tabular_figures())
                                    .text_color(usage_text_color(entry.weekly).to_hsla())
                                    .child(weekly),
                            )
                            .child(div().text_color(colors::TEXT_MUTED.to_hsla()).child("wk")),
                    ),
            )
            .children(knows_a_reset.then(|| {
                div()
                    .flex()
                    .items_center()
                    .gap(unit(8.0))
                    .pl(unit(17.0))
                    .text_size(unit(10.5))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(unit(2.0))
                            .child("5h")
                            .child(
                                div()
                                    .debug_selector(move || reset_five_selector.clone())
                                    .child(five_reset),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(unit(2.0))
                            .child("wk")
                            .child(
                                div()
                                    .debug_selector(move || reset_week_selector.clone())
                                    .child(week_reset),
                            ),
                    )
            }))
    }
}

impl UsageTable {
    pub(super) fn harness_row(
        &self,
        harness: HarnessKind,
        observed: &UsageGetResult,
        progress: f32,
    ) -> Div {
        let entry = observed.harnesses.get(harness.as_str());
        let label = self.harness_label(harness, entry);
        let windows = entry.map_or(&[][..], |snapshot| &snapshot.windows);
        let periods = Period::ALL.map(|period| {
            let mut windows = windows
                .iter()
                .filter(|window| {
                    WindowLength::classify(window.duration_seconds).matches_period(period)
                })
                .peekable();
            let mut cell = div()
                .flex_1()
                .min_w(unit(0.0))
                .flex()
                .flex_col()
                .gap(unit(5.0));
            if windows.peek().is_none() {
                return cell.child(tick_bar(harness, period, None, progress));
            }
            for window in windows {
                cell = cell.child(tick_bar(harness, period, Some(window), progress).when(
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
                                .text_size(unit(11.5))
                                .text_color(colors::TEXT_2.to_hsla())
                                .child(window.label.clone()),
                        )
                    },
                ));
            }
            cell
        });
        let models = windows
            .iter()
            .filter(|window| WindowLength::classify(window.duration_seconds).is_extra_row())
            .map(|window| {
                let length = WindowLength::classify(window.duration_seconds);
                let target = percent_label(window.used_percent, "—");
                let displayed = fill_label(window.used_percent, progress, "—");
                div()
                    .debug_selector(|| format!("usage-unclassified-{}-{target}", window.label))
                    .flex()
                    .items_center()
                    .gap(unit(20.0))
                    .child(
                        div()
                            .w(unit(170.0))
                            .flex_none()
                            .text_color(colors::TEXT_2.to_hsla())
                            .child(length.row_label()),
                    )
                    .child(div().flex_1().min_w(unit(0.0)).child(window.label.clone()))
                    .child(
                        div()
                            .flex_none()
                            .w(unit(PERCENT_COLUMN_WIDTH))
                            .whitespace_nowrap()
                            .text_right()
                            .text_color(colors::TEXT.to_hsla())
                            .font_features(tabular_figures())
                            .child(displayed),
                    )
            });
        div()
            .debug_selector(move || format!("usage-row-{}", harness.as_str()))
            .w_full()
            .flex()
            .flex_col()
            .justify_center()
            .gap(unit(5.0))
            .min_h(unit(46.0))
            .border_t_1()
            .border_color(colors::BORDER_FAINT.to_hsla())
            .child(
                div()
                    .flex()
                    .gap(unit(20.0))
                    .items_center()
                    .child(label)
                    .children(periods),
            )
            .children(models)
    }

    fn harness_label(&self, harness: HarnessKind, entry: Option<&UsageSnapshot>) -> Div {
        let name = harness.display_name();
        let account = entry
            .and_then(|snapshot| snapshot.account.as_deref())
            .map(str::trim)
            .filter(|account| !account.is_empty())
            .map(str::to_owned);
        div()
            .w(unit(170.0))
            .flex_none()
            .flex()
            .flex_col()
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(colors::TEXT.to_hsla())
                    .child(name),
            )
            .when_some(account, |label, account| {
                let selector = format!("usage-table-{}-account-{account}", harness.as_str());
                let presence_selector = format!("usage-table-{}-account", harness.as_str());
                label.child(
                    div()
                        .min_w(unit(0.0))
                        .debug_selector(move || presence_selector.clone())
                        .child(
                            div()
                                .truncate()
                                .font_family(self.fonts.mono.clone())
                                .font_features(crate::theme::mono_no_ligatures())
                                .text_size(unit(10.5))
                                .text_color(colors::TEXT_MUTED.to_hsla())
                                .debug_selector(move || selector.clone())
                                .child(account),
                        ),
                )
            })
            .when(
                entry.is_some_and(|snapshot| snapshot.status == UsageStatus::Limited),
                |label| {
                    label.child(
                        div()
                            .text_size(unit(11.0))
                            .text_color(colors::WARNING.to_hsla())
                            .debug_selector(move || format!("usage-limited-{}", harness.as_str()))
                            .child("Limit reached"),
                    )
                },
            )
            .when(
                entry.is_some_and(|snapshot| snapshot.status == UsageStatus::Unsupported),
                |label| {
                    label.child(
                        div()
                            .text_size(unit(11.0))
                            .text_color(colors::TEXT_MUTED.to_hsla())
                            .child("Unsupported"),
                    )
                },
            )
            .when(
                entry.is_some_and(|snapshot| snapshot.refresh_after_sign_in),
                |label| {
                    label.child(
                        div()
                            .text_size(unit(11.0))
                            .text_color(colors::WARNING.to_hsla())
                            .debug_selector(move || {
                                format!("usage-refresh-after-sign-in-{}", harness.as_str())
                            })
                            .child("Sign in, then refresh Usage."),
                    )
                },
            )
            .when(
                entry.is_some_and(|snapshot| snapshot.stale && !snapshot.refresh_after_sign_in),
                |label| {
                    label.child(
                        div()
                            .text_size(unit(11.0))
                            .text_color(colors::TEXT_MUTED.to_hsla())
                            .child("Stale"),
                    )
                },
            )
    }
}
