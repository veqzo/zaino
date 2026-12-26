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
