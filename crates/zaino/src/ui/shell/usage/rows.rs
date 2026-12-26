use super::*;

impl UsageSidebar {
    pub(super) fn harness_rows(
        &mut self,
        snapshot: &UsageSidebarSnapshot,
        observed: &UsageGetResult,
        now: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::Stateful<Div>> {
        let reduce_motion = snapshot.reduce_motion;
        let period = snapshot.period;
        let visible: Vec<HarnessKind> = HarnessKind::ALL
            .into_iter()
            .filter(|harness| !snapshot.hidden.contains(harness))
            .collect();
        visible
            .into_iter()
            .map(|harness| {
                let value = observed
                    .harnesses
                    .get(harness.as_str())
                    .map_or(&[][..], |entry| &entry.windows)
                    .iter()
                    .filter(|window| {
                        WindowLength::classify(window.duration_seconds).matches_period(period)
                    })
                    .filter_map(|window| window.used_percent)
                    .max_by(f64::total_cmp);
                let percent = percent_label(value, "unknown");
                let tint = bar_color(harness, value);
                let percent_tint = usage_text_color(value);
                let ratio = value.map_or(0.0, percent_ratio);
                let motion = self
                    .bars
                    .entry(harness)
                    .or_insert_with(|| BarMotion::new(ratio, tint, reduce_motion, now));
                motion.prepare(ratio, tint, reduce_motion, now);
                if motion.active_at(now) && window.is_visible() {
                    crate::ui::next_motion_frame(window);
                }
                let displayed_ratio = motion.width_at(now);
                let displayed_tint = motion.tint_at(now);
                let shell = self.shell.clone();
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
                    .on_click(cx.listener(move |_, _, window, cx| {
                        if let Some(shell) = shell.upgrade() {
                            shell.update(cx, |shell, cx| {
                                shell.activate_sidebar(
                                    crate::model::SidebarItem::Lineups,
                                    window,
                                    cx,
                                );
                            });
                        }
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
            .collect::<Vec<_>>()
    }

    pub(super) fn pin_menu(
        &self,
        snapshot: &UsageSidebarSnapshot,
        cx: &mut Context<Self>,
    ) -> gpui::Deferred {
        let options = HarnessKind::ALL.into_iter().map(|harness| {
            let mark = if snapshot.hidden.contains(&harness) {
                " "
            } else {
                "✓"
            };
            let label = format!("{mark}  {}", harness.display_name());
            let shell = self.shell.clone();
            button(harness.as_str(), label).on_click(cx.listener(move |_, _, _, cx| {
                if let Some(shell) = shell.upgrade() {
                    shell.update(cx, |shell, cx| {
                        if !shell.usage.hidden.remove(&harness) {
                            shell.usage.hidden.insert(harness);
                        }
                        cx.notify();
                    });
                }
            }))
        });
        let close_shell = self.shell.clone();
        crate::ui::layers::Layer::Popover.raise(crate::ui::components::Popover(
            "usage-entry",
            div()
                .id("usage-options")
                .on_mouse_down_out(cx.listener(move |_, _, window, cx| {
                    if let Some(shell) = close_shell.upgrade() {
                        shell.update(cx, |shell, cx| {
                            shell.close_pins(window, cx);
                            cx.stop_propagation();
                        });
                    }
                }))
                .absolute()
                .right_0()
                .top(crate::theme::unit(32.))
                .p(crate::theme::unit(4.))
                .flex()
                .flex_col()
                .children(options),
        ))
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
            .when(entry.is_some_and(|snapshot| snapshot.stale), |label| {
                label.child(
                    div()
                        .text_size(unit(11.0))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child("Stale"),
                )
            })
    }
}
