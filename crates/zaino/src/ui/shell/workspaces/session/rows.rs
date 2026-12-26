use super::*;

impl ZainoShell {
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
