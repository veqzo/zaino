use super::*;

impl ZainoShell {
    pub(super) fn plan_row(plan: &timeline::Plan, seq: u64, render: &mut RowRender<'_>) -> Div {
        let steps = &plan.steps;
        let done = steps
            .iter()
            .filter(|step| step.status == StepStatus::Done)
            .count();
        let now = render.now;
        let reduce = render.reduce;
        let segment_colors = {
            let mut bar = plan.bar.borrow_mut();
            let mut segments = Vec::with_capacity(steps.len());
            let mut active = false;
            for (index, step) in steps.iter().enumerate() {
                let target = step_bar_color(step.status);
                if index >= bar.len() {
                    bar.push(ColorTransition::settled(target, PLAN_COLOR_DURATION));
                }
                let transition = &mut bar[index];
                active = transition.retarget_at(target, now, reduce, PLAN_COLOR_DURATION) || active;
                segments.push(transition.color_at(now));
            }
            bar.truncate(steps.len());
            if active {
                crate::ui::next_motion_frame(render.window);
            }
            segments
        };
        div().child(
            marked("plan", seq)
                .rounded(unit(16.0))
                .bg(colors::BG_CARD.to_hsla())
                .border_1()
                .border_color(colors::BORDER_CARD.to_hsla())
                .px(unit(16.0))
                .py(unit(14.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child("Plan"))
                        .child(
                            div()
                                .text_color(colors::TEXT_3.to_hsla())
                                .child(format!("{done}/{}", steps.len())),
                        ),
                )
                .child(
                    div().my(unit(8.0)).flex().gap(unit(3.0)).children(
                        segment_colors
                            .into_iter()
                            .enumerate()
                            .map(|(index, color)| {
                                div()
                                    .debug_selector(move || {
                                        format!("session-plan-segment-{seq}-{index}")
                                    })
                                    .h(unit(5.0))
                                    .flex_1()
                                    .rounded(unit(3.0))
                                    .bg(color)
                            }),
                    ),
                )
                .children(steps.iter().map(|step| {
                    div()
                        .flex()
                        .items_center()
                        .gap(unit(10.0))
                        .h(unit(24.0))
                        .text_color(step_text_color(step.status).to_hsla())
                        .child(
                            div()
                                .size(unit(7.0))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(step_dot_color(step.status).to_hsla()),
                        )
                        .child(step.text.clone())
                })),
        )
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "timeline row and card counts fit in f32 pixels"
    )]
    pub(super) fn tool_row(
        &self,
        tool: &Tool,
        seq: u64,
        toggle: impl FnOnce(&'static str) -> gpui::Stateful<Div>,
        render: &mut RowRender<'_>,
    ) -> Div {
        let (output, output_active) = tool.output_anim.borrow_mut().value(
            tool.expanded,
            render.now,
            render.reduce,
            TOOL_OUTPUT_DURATION,
        );
        if output_active {
            crate::ui::next_motion_frame(render.window);
        }
        let appearance = tool_appearance(&tool.status);
        let mut tool_row = div()
            .font_family(self.fonts.mono.clone())
            .text_size(unit(12.0))
            .text_color(appearance.row.to_hsla());
        tool_row = tool_row.child(
            toggle("tool")
                .role(Role::Button)
                .aria_label(tool_accessible_label(tool))
                .aria_expanded(tool.expanded)
                .px(unit(4.0))
                .py(unit(2.0))
                .rounded(unit(7.0))
                .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                .child(render.text(0, tool.title_part())),
        );
        if output > 0.0 && !tool.output.is_empty() {
            // The output parts follow the title part.
            let mut part = 0;
            let lines: usize = tool
                .output
                .iter()
                .map(|text| text.lines().count().max(1))
                .sum();
            let content_height = 14.0 + 17.0 * lines as f32;
            tool_row = tool_row.child(
                marked("tool-output", seq)
                    .h(unit(content_height * output))
                    .overflow_hidden()
                    .child(
                        div()
                            .mt(unit(6.0))
                            .border_l(unit(2.0))
                            .border_color(appearance.rule.to_hsla())
                            .pl(unit(12.0))
                            .py(unit(4.0))
                            .text_size(unit(11.5))
                            .line_height(unit(17.0))
                            .text_color(appearance.output.to_hsla())
                            .children(tool.output_lines().map(|line| {
                                part += 1;
                                div().child(render.text(part, Part::new(line.to_owned())))
                            })),
                    ),
            );
        }
        let mut part = if tool.expanded {
            tool.output_lines().count()
        } else {
            0
        };
        for (index, diff) in tool.diffs.iter().enumerate() {
            let mut text = |shown: Part| {
                part += 1;
                render.text(part, shown)
            };
            tool_row = tool_row.child(
                div()
                    .id(("diff", index))
                    .debug_selector(move || format!("session-diff-{seq}"))
                    .mt(unit(8.0))
                    .rounded(unit(14.0))
                    .bg(colors::BG_CARD.to_hsla())
                    .overflow_hidden()
                    .border_1()
                    .border_color(colors::BORDER_CARD.to_hsla())
                    .line_height(gpui::relative(1.8))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(
                        div()
                            .px(unit(14.0))
                            .py(unit(7.0))
                            .bg(colors::BG_INPUT.to_hsla())
                            .flex()
                            .justify_between()
                            .child(text(Part::new(diff.path.clone())))
                            .child(format!("+{} −{}", diff.added, diff.removed)),
                    )
                    .when(diff.removed > 0, |el| {
                        el.child(
                            div()
                                .px(unit(14.0))
                                .py(unit(3.0))
                                .bg(colors::DIFF_REMOVED.to_hsla())
                                .child(text(Part::new(diff.before.clone()))),
                        )
                    })
                    .when(diff.added > 0, |el| {
                        el.child(
                            div()
                                .px(unit(14.0))
                                .py(unit(3.0))
                                .bg(colors::DIFF_ADDED.to_hsla())
                                .child(text(Part::new(diff.after.clone()))),
                        )
                    }),
            );
        }
        tool_row
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "timeline row and card counts fit in f32 pixels"
    )]
    pub(super) fn deck_row(
        &self,
        deck: &timeline::Deck,
        seq: u64,
        toggle: impl FnOnce(&'static str) -> gpui::Stateful<Div>,
        render: &mut RowRender<'_>,
    ) -> Div {
        let (fan, fan_active) = deck.fan.borrow_mut().value(
            deck.expanded,
            render.now,
            render.reduce,
            DECK_FAN_DURATION,
        );
        if fan_active {
            crate::ui::next_motion_frame(render.window);
        }
        let tools = &deck.tools;
        let stack = tools.len().min(3);
        let collapsed_height = 56.0 + 12.0 * stack.saturating_sub(1) as f32 + 2.0;
        let fanned_height = 56.0 + 64.0 * tools.len().saturating_sub(1) as f32 + 2.0;
        let height = collapsed_height + (fanned_height - collapsed_height) * fan;
        let count = if deck.expanded { tools.len() } else { stack };
        let mut deck_element = toggle("deck").relative().w_full().h(unit(height));
        for index in (0..count).rev() {
            let inset = 16.0 * index as f32 * (1.0 - fan);
            let top = (12.0 + (64.0 - 12.0) * fan) * index as f32;
            let tool = &tools[index];
            let selector = if deck.expanded && index == 0 {
                format!("session-sub-agent-{seq}")
            } else {
                format!("session-sub-agent-card-{seq}-{index}")
            };
            let (state_label, state_color) = subagent_state(&tool.status);
            let subtitle = tool.subtitle();
            let card = div()
                .id(gpui::SharedString::from(format!(
                    "sub-agent-card-{seq}-{index}"
                )))
                .debug_selector(move || selector.clone())
                .absolute()
                .top(unit(top))
                .left(unit(inset))
                .right(unit(inset))
                .h(unit(56.0))
                .rounded(unit(14.0))
                .border_1()
                .border_color(colors::BORDER_POPOVER.to_hsla())
                .bg(colors::SUBAGENT_BG[index % 3].to_hsla())
                .shadow(vec![BoxShadow {
                    color: Hsla {
                        h: 0.0,
                        s: 0.0,
                        l: 0.0,
                        a: 0.4,
                    },
                    offset: gpui::point(px(0.0), unit(10.0).to_pixels(render.window.rem_size())),
                    blur_radius: unit(24.0).to_pixels(render.window.rem_size()),
                    spread_radius: px(0.0),
                    inset: false,
                }])
                .px(unit(16.0))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex_1()
                        .min_w(unit(0.0))
                        .flex()
                        .flex_col()
                        .gap(unit(2.0))
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .truncate()
                                .child(tool.title.replace('\n', "\\n")),
                        )
                        .when_some(subtitle, |el, subtitle| {
                            el.child(
                                div()
                                    .font_family(self.fonts.mono.clone())
                                    .text_size(unit(11.0))
                                    .text_color(colors::TEXT_3.to_hsla())
                                    .truncate()
                                    .child(subtitle),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(unit(12.5))
                        .text_color(state_color.to_hsla())
                        .child(state_label),
                );
            deck_element = deck_element.child(card);
        }
        div().child(deck_element)
    }

    pub(super) fn permission_title(
        &self,
        id: &str,
        index: usize,
        seq: u64,
        row: &Permission,
        shell: &WeakEntity<Self>,
    ) -> Div {
        let (title, expandable) = match row.status {
            PermissionStatus::Pending => ("Permission required".to_owned(), false),
            PermissionStatus::Answered(decision) => answered_permission_title_for(
                decision,
                row.progress.as_deref(),
                row.result.as_deref(),
                row.result_kind,
            ),
            PermissionStatus::Expired => ("Permission expired".to_owned(), false),
        };
        let selector_title = title.clone();
        let title_text = div()
            .debug_selector(move || format!("session-permission-title-{seq}-{selector_title}"))
            .flex_1()
            .min_w(unit(0.0))
            .truncate()
            .child(title);
        let title_line = div()
            .debug_selector(move || format!("session-permission-title-line-{seq}"))
            .flex()
            .flex_1()
            .min_w(unit(0.0))
            .child(title_text);
        let mut title_row = div().flex().items_center().justify_between().gap(unit(8.0));
        title_row = match row.status {
            PermissionStatus::Answered(_) => {
                let mut answered = marked("permission-answered", seq)
                    .flex()
                    .flex_1()
                    .min_w(unit(0.0))
                    .child(title_line);
                if expandable {
                    // A drag over the title opens nothing.
                    let id = id.to_owned();
                    let shell = shell.clone();
                    answered = answered.keyboard_control().cursor_pointer().on_click(
                        move |event, _, cx| {
                            drop(shell.update(cx, |shell, cx| {
                                if shell.click_selected_text(event) {
                                    return;
                                }
                                if let Some(timeline) =
                                    shell.workspace_shell.sessions.timelines.get_mut(&id)
                                {
                                    timeline.toggle(index);
                                    cx.notify();
                                }
                            }));
                        },
                    );
                }
                title_row.child(answered)
            }
            PermissionStatus::Expired => {
                title_row.child(marked("permission-expired", seq).child(title_line))
            }
            PermissionStatus::Pending => title_row.child(title_line),
        };
        if !row.policy_files.is_empty() {
            let policy_label = row
                .policy_files
                .iter()
                .map(AsRef::as_ref)
                .collect::<Vec<_>>()
                .join(", ");
            let policy_selector = format!("session-permission-policy-{seq}-{policy_label}");
            title_row = title_row.child(
                div()
                    .debug_selector(move || format!("session-permission-policy-{seq}"))
                    .flex_shrink_0()
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .font_family(self.fonts.mono.clone())
                    .child(
                        div()
                            .debug_selector(move || policy_selector.clone())
                            .child(policy_label),
                    ),
            );
        }
        title_row
    }
}
