use super::*;

impl EffectiveConfigView {
    pub(super) fn render_body(&mut self, cx: &mut Context<Self>, now: Instant) -> AnyElement {
        match self.model.state() {
            EffectiveState::Empty => self.render_empty(cx),
            EffectiveState::Idle => centered_message(
                "Press Enter to load this directory",
                "Effective config updates when you confirm the path.",
                colors::TEXT_3.to_hsla(),
                None,
            ),
            EffectiveState::Loading => centered_message(
                "Loading Effective config…",
                "Asking zaino-daemon what this directory loads.",
                colors::TEXT_3.to_hsla(),
                None,
            ),
            EffectiveState::Error(reason) => centered_message(
                "Could not load Effective config",
                &reason,
                colors::DANGER.to_hsla(),
                Some(Box::new(cx.listener(|view, _, _, cx| view.compute(cx)))),
            ),
            EffectiveState::DirectoryIssue(reason) => {
                let mut column = div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(unit(8.0));
                for notice in self.model.notices() {
                    column = column.child(notice_card(notice.to_owned()));
                }
                column
                    .child(centered_message(
                        "Directory unavailable",
                        &reason,
                        colors::DANGER.to_hsla(),
                        None,
                    ))
                    .into_any_element()
            }
            EffectiveState::Ready => self.render_ready(cx, now),
        }
    }

    fn render_empty(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let suggestions: Vec<_> = self
            .model
            .visible_suggestions()
            .into_iter()
            .cloned()
            .collect();
        let mut column = div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(unit(8.0))
            .child(
                div()
                    .text_size(unit(16.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors::TEXT.to_hsla())
                    .child("Pick a directory to see what loads there."),
            )
            .child(
                div()
                    .max_w(unit(420.0))
                    .text_size(unit(12.0))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child("Recent directories and git repositories under your configured roots appear here."),
            );
        if let LoadStatus::Error(reason) = self.model.suggest_status() {
            column = column.child(feedback_line(reason, colors::DANGER));
        }
        if !suggestions.is_empty() {
            let mut list = div()
                .id("effective-empty-suggestions")
                .mt(unit(8.0))
                .w(unit(430.0))
                .max_h(unit(240.0))
                .overflow_y_scroll()
                .p(unit(5.0))
                .rounded(unit(12.0))
                .border_1()
                .border_color(colors::BORDER_CARD.to_hsla())
                .bg(colors::BG_CARD.to_hsla())
                .flex()
                .flex_col()
                .gap(unit(1.0));
            for (index, entry) in suggestions.into_iter().enumerate() {
                let path = entry.path.clone();
                list = list.child(
                    div()
                        .id(gpui::ElementId::named_usize(
                            "effective-empty-suggestion",
                            index,
                        ))
                        .h(unit(30.0))
                        .px(unit(8.0))
                        .rounded(unit(8.0))
                        .flex()
                        .items_center()
                        .gap(unit(8.0))
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .keyboard_control()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.model.set_dir(path.clone());
                            view.compute(cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w(unit(0.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis_start()
                                .font_family(self.fonts.mono.clone())
                                .font_features(crate::theme::mono_no_ligatures())
                                .text_size(unit(11.0))
                                .text_color(colors::TEXT_2.to_hsla())
                                .child(entry.path),
                        )
                        .child(
                            div()
                                .text_size(unit(10.0))
                                .text_color(colors::TEXT_MUTED.to_hsla())
                                .child(suggestion_origin_label(entry.origin)),
                        ),
                );
            }
            column = column.child(crate::ui::scrollbar::scrolled(
                "effective-empty-suggestions",
                list,
            ));
        }
        column.into_any_element()
    }

    fn render_ready(&mut self, cx: &mut Context<Self>, now: Instant) -> AnyElement {
        let mut column = div()
            .debug_selector(|| "effective-content".into())
            .w_full()
            .max_w(unit(760.0))
            .flex()
            .flex_col()
            .gap(unit(14.0));
        for notice in self.model.notices() {
            column = column.child(notice_card(notice.to_owned()));
        }
        if self.model.pending_import().is_some() {
            column = column.child(self.render_import_confirm(cx));
        } else if let Some(error) = self.model.action().error.as_deref() {
            column = column.child(feedback_line(error, colors::DANGER));
        } else if let Some(message) = self.model.action().message.as_deref() {
            column = column.child(feedback_line(message, colors::SUCCESS));
        }
        column = column.child(self.render_summary(now));

        let at_start: Vec<_> = self.model.at_start_rows().cloned().collect();
        if at_start.is_empty() {
            column = column.child(
                div()
                    .text_size(unit(12.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child("Nothing loads at start for this directory."),
            );
        } else {
            column = column.child(self.render_group("AT START", &at_start, cx));
        }
        let on_demand: Vec<_> = self.model.on_demand_rows().cloned().collect();
        if !on_demand.is_empty() {
            column = column.child(self.render_group("ON DEMAND", &on_demand, cx));
        }

        crate::ui::scrollbar::scrolled(
            "effective-scroll",
            div()
                .id("effective-scroll")
                .flex_1()
                .min_h(unit(0.0))
                .overflow_y_scroll()
                .flex()
                .justify_center()
                .child(column),
        )
        .into_any_element()
    }

    fn render_import_confirm(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(pending) = self.model.pending_import().cloned() else {
            return div().into_any_element();
        };
        let paths = pending.store_paths.join(", ");
        let (title, action) = match pending.kind {
            ImportConfirmationKind::DestinationExists => ("Store file already exists", "Overwrite"),
            ImportConfirmationKind::UnconfirmedChanges => ("Unconfirmed import changes", "Confirm"),
        };
        div()
            .w_full()
            .p(unit(12.0))
            .rounded(unit(11.0))
            .border_1()
            .border_color(colors::NOTICE_BORDER.to_hsla())
            .bg(colors::NOTICE_BG.to_hsla())
            .flex()
            .items_center()
            .gap(unit(10.0))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(unit(2.0))
                    .child(
                        div()
                            .text_size(unit(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors::TEXT.to_hsla())
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(unit(11.0))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child(format!("{paths} would change. Overwrite?")),
                    ),
            )
            .child(
                div()
                    .id("effective-import-overwrite")
                    .px(unit(10.0))
                    .py(unit(5.0))
                    .rounded(unit(7.0))
                    .bg(colors::PRIMARY_BG.to_hsla())
                    .text_size(unit(11.0))
                    .text_color(colors::PRIMARY_FG.to_hsla())
                    .cursor_pointer()
                    .hover(|style| style.bg(colors::PRIMARY_HOVER.to_hsla()))
                    .keyboard_control()
                    .on_click(cx.listener(|view, _, _, cx| view.confirm_overwrite_import(cx)))
                    .child(action),
            )
            .child(
                div()
                    .id("effective-import-cancel")
                    .px(unit(8.0))
                    .py(unit(5.0))
                    .rounded(unit(7.0))
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_3.to_hsla())
                    .cursor_pointer()
                    .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                    .keyboard_control()
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.model.cancel_pending_import();
                        cx.notify();
                    }))
                    .child("Cancel"),
            )
            .into_any_element()
    }

    fn render_summary(&mut self, now: Instant) -> AnyElement {
        let count = if self.reduce_motion {
            self.model.at_start_tokens()
        } else {
            self.count_up.displayed()
        };
        let total_text = format!("≈{}", crate::model::format_tokens(count));
        let total_selector = format!("effective-total-value-{total_text}");
        let totals = self.model.category_totals();
        let targets = segment_fractions(totals.map(|total| total.tokens));
        self.category_bar.retarget_at(targets, now);
        let values = self.category_bar.values_at(now);
        let bar = Self::render_category_bar(&totals, &values);
        let legend = totals
            .iter()
            .map(|total| {
                format!(
                    "{} {}",
                    category_legend(total.category),
                    crate::model::format_tokens(total.tokens)
                )
            })
            .collect::<Vec<_>>()
            .join(" · ");
        let legend_selector = format!("effective-legend-{legend}");

        surface()
            .debug_selector(|| "effective-summary".into())
            .px(unit(16.0))
            .py(unit(14.0))
            .flex()
            .flex_col()
            .gap(unit(10.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(unit(2.0))
                    .child(
                        div()
                            .debug_selector(|| "effective-total".into())
                            .font_features(tabular_figures())
                            .text_size(unit(34.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors::TEXT.to_hsla())
                            .child(
                                div()
                                    .debug_selector(move || total_selector.clone())
                                    .child(total_text),
                            ),
                    )
                    .child(
                        div()
                            .debug_selector(|| "effective-total-label".into())
                            .text_size(unit(11.0))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child("≈ tokens at start"),
                    ),
            )
            .child(bar)
            .child(
                div()
                    .debug_selector(move || legend_selector.clone())
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(legend),
            )
            .into_any_element()
    }

    pub(crate) fn render_category_bar(
        totals: &[crate::model::effective::CategoryTotal; BAR_SEGMENTS],
        values: &[f32; BAR_SEGMENTS],
    ) -> AnyElement {
        let mut bar = div()
            .h(unit(7.0))
            .w_full()
            .rounded(unit(4.0))
            .overflow_hidden()
            .bg(colors::TRACK.to_hsla())
            .flex();
        for (index, (total, value)) in totals.iter().zip(values).enumerate() {
            bar = bar.child(
                div()
                    .debug_selector(move || format!("category-bar-segment-{index}"))
                    .h_full()
                    .w(relative(*value))
                    .flex_shrink_0()
                    .bg(category_color(total.category).to_hsla()),
            );
        }
        bar.into_any_element()
    }

    fn render_group(
        &mut self,
        label: &'static str,
        rows: &[EffectiveConfigRowDto],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut group = div().flex().flex_col().gap(unit(2.0)).child(
            div()
                .debug_selector(move || format!("effective-group-{label}"))
                .pb(unit(4.0))
                .child(section_label(label)),
        );
        for (index, row) in rows.iter().enumerate() {
            group = group.child(self.render_row(row, label, index, cx));
        }
        group.into_any_element()
    }

    fn render_row(
        &mut self,
        row: &EffectiveConfigRowDto,
        group: &'static str,
        index: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let source = source_kind(row);
        let action = row_action(row);
        let row_key = format!("effective-row-{group}-{index}");
        let row_selector = row_key.clone();
        let group_name = SharedString::from(row_key.clone());
        let drifted = matches!(&source, SourceKind::Zaino { drifted: true, .. });
        let hint = token_hint(row).map(str::to_owned);

        let mut row_element = div()
            .id(SharedString::from(row_key))
            .debug_selector(move || row_selector)
            .group(group_name.clone())
            .h(unit(40.0))
            .px(unit(8.0))
            .rounded(unit(9.0))
            .flex()
            .items_center()
            .gap(unit(9.0))
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()));
        if let Some(action) = action.clone()
            && matches!(&action, RowAction::OpenInFiles { .. })
        {
            row_element = row_element.cursor_pointer().keyboard_control().on_click(
                cx.listener(move |view, _, _, cx| view.on_row_action(action.clone(), cx)),
            );
        }

        let name_and_path = div()
            .flex_1()
            .min_w(unit(0.0))
            .flex()
            .flex_col()
            .gap(unit(1.0))
            .child(
                div()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(self.fonts.mono.clone())
                    .font_features(crate::theme::mono_no_ligatures())
                    .text_size(unit(11.5))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(row.name.clone()),
            )
            .child(
                div()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_start()
                    .font_family(self.fonts.mono.clone())
                    .font_features(crate::theme::mono_no_ligatures())
                    .text_size(unit(10.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(row.path.clone()),
            );

        row_element = row_element
            .child(
                div()
                    .size(unit(7.0))
                    .rounded_full()
                    .bg(category_color(bar_category(row.category)).to_hsla()),
            )
            .child(name_and_path);

        row_element = row_element.child(render_source_pill(&source));
        if let Some(action) = action {
            let button = match &action {
                RowAction::OpenInEditor { .. } => {
                    Some(("Open in editor", "effective-open-editor", colors::INFO))
                }
                RowAction::Import { .. } => Some(("Import", "effective-import", colors::WARNING)),
                RowAction::OpenInFiles { .. } => None,
            };
            if let Some((label, id, color)) = button {
                let busy = self.model.action().busy;
                let mut action_button = div()
                    .id(SharedString::from(format!("{id}-{group}-{index}")))
                    .opacity(if busy { 0.45 } else { 0.0 })
                    .px(unit(6.0))
                    .py(unit(2.0))
                    .rounded(unit(6.0))
                    .text_size(unit(10.5))
                    .text_color(color.to_hsla())
                    .child(label);
                if let RowAction::OpenInEditor { path } = &action
                    && let Err(reason) = self.editor.path(path)
                {
                    action_button = action_button
                        .opacity(0.45)
                        .tooltip(crate::ui::sync_row::sync_tooltip(reason.into()));
                } else if !busy {
                    action_button = action_button
                        .group_hover(group_name.clone(), |style| style.opacity(1.0))
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::BG_SELECTED.to_hsla()))
                        .keyboard_control()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.on_row_action(action.clone(), cx);
                        }));
                }
                row_element = row_element.child(action_button);
            }
        }
        let token_label_text = token_label(row);
        let token_selector = format!("effective-token-{group}-{index}-{token_label_text}");
        let token = div()
            .debug_selector(move || token_selector.clone())
            .font_family(self.fonts.mono.clone())
            .font_features(crate::theme::mono_tabular_features())
            .text_size(unit(11.0))
            .text_color(colors::TEXT_3.to_hsla())
            .child(token_label_text);
        row_element = row_element.child(token);
        if let Some(hint) = hint {
            row_element = row_element.child(
                div()
                    .max_w(unit(200.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(unit(10.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(hint),
            );
        }
        if drifted {
            row_element = row_element.child(
                div()
                    .debug_selector(move || format!("effective-drift-dot-{group}-{index}"))
                    .size(unit(6.0))
                    .rounded_full()
                    .bg(colors::ACCENT.to_hsla()),
            );
        }

        if let SourceKind::Leak { reason, hint } = &source {
            let color = source_note_color(&source).unwrap_or(colors::TEXT_MUTED);
            div()
                .flex()
                .flex_col()
                .child(row_element)
                .child(
                    div()
                        .px(unit(24.0))
                        .pb(unit(6.0))
                        .text_size(unit(10.5))
                        .text_color(color.to_hsla())
                        .child(format!("{reason} {hint}")),
                )
                .into_any_element()
        } else {
            row_element.into_any_element()
        }
    }
}

fn notice_card(text: String) -> AnyElement {
    div()
        .w_full()
        .px(unit(14.0))
        .py(unit(10.0))
        .rounded(unit(11.0))
        .border_1()
        .border_color(colors::NOTICE_BORDER.to_hsla())
        .bg(colors::NOTICE_BG.to_hsla())
        .text_size(unit(12.0))
        .text_color(colors::TEXT_2.to_hsla())
        .child(text)
        .into_any_element()
}

fn feedback_line(text: &str, color: ColorToken) -> AnyElement {
    div()
        .text_size(unit(12.0))
        .text_color(color.to_hsla())
        .child(text.to_owned())
        .into_any_element()
}

fn centered_message(
    title: &str,
    body: &str,
    color: gpui::Hsla,
    retry: Option<RetryHandler>,
) -> AnyElement {
    let mut column = div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(unit(8.0))
        .child(
            div()
                .text_size(unit(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors::TEXT.to_hsla())
                .child(title.to_owned()),
        )
        .child(
            div()
                .max_w(unit(440.0))
                .text_size(unit(12.0))
                .text_color(color)
                .child(body.to_owned()),
        );
    if let Some(retry) = retry {
        column = column.child(
            div()
                .id("effective-retry")
                .mt(unit(4.0))
                .px(unit(14.0))
                .py(unit(6.0))
                .rounded(unit(8.0))
                .border_1()
                .border_color(colors::BORDER.to_hsla())
                .text_size(unit(12.0))
                .text_color(colors::TEXT_2.to_hsla())
                .cursor_pointer()
                .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                .keyboard_control()
                .on_click(retry)
                .child("Retry"),
        );
    }
    column.into_any_element()
}

const fn category_legend(category: BarCategory) -> &'static str {
    match category {
        BarCategory::Skills => "skills",
        BarCategory::Mcp => "MCP",
        BarCategory::Rules => "rules",
        BarCategory::Policy => "policy",
    }
}
