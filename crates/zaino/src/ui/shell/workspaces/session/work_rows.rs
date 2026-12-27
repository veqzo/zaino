//! Rendering for uniform work lines, bounded output/diff boxes, and folded user messages.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, InteractiveElement as _, ListState, ParentElement as _, Role, ScrollEvent,
    StatefulInteractiveElement as _, Styled as _, WeakEntity, div,
};

use super::motion::TOOL_OUTPUT_DURATION;
use super::timeline::{Diff, Tool, WorkGroupRow};
use super::work_lines::{
    DiffLineKind, USER_WRAP_CHARS, WORK_BOX_MAX_HEIGHT, fold_user_message, summarize_work_group,
};
use super::{RowRender, ZainoShell, marked};
use crate::theme::{colors, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::selection::Part;

const BOX_CHROME_HEIGHT: f32 = 18.0;
const OUTPUT_LINE_HEIGHT: f32 = 17.0;
const DIFF_HEADER_HEIGHT: f32 = 30.0;
const DIFF_LINE_HEIGHT: f32 = 21.6;

/// Shared row context passed through work-line rendering helpers.
#[derive(Clone, Copy)]
pub(super) struct WorkRowContext<'a> {
    pub(super) id: &'a str,
    pub(super) row_id: u64,
    pub(super) list: &'a ListState,
    pub(super) shell: &'a WeakEntity<ZainoShell>,
}

#[derive(Clone, Copy)]
struct WorkItemId {
    row_seq: u64,
    item_ix: Option<usize>,
}

impl WorkItemId {
    fn single(row_seq: u64) -> Self {
        Self {
            row_seq,
            item_ix: None,
        }
    }

    fn grouped(row_seq: u64, item_ix: usize) -> Self {
        Self {
            row_seq,
            item_ix: Some(item_ix),
        }
    }

    fn label(self) -> String {
        match self.item_ix {
            Some(ix) => format!("{}-{}", self.row_seq, ix + 1),
            None => self.row_seq.to_string(),
        }
    }

    fn element_id(self, kind: &'static str) -> String {
        format!("{kind}-{}", self.label())
    }
}

impl ZainoShell {
    /// Renders a user message bubble, folding messages taller than 20 visual lines.
    pub(super) fn render_user_message(
        id: &str,
        row_id: u64,
        seq: u64,
        text: &gpui::SharedString,
        expanded: bool,
        shell: &WeakEntity<Self>,
        render: &RowRender<'_>,
    ) -> Div {
        let folded = fold_user_message(text, USER_WRAP_CHARS);
        let is_foldable = folded.is_some();
        let shown = if !expanded && let Some(preview) = folded {
            gpui::SharedString::from(preview)
        } else {
            text.clone()
        };
        let mut bubble = marked("user", seq)
            .max_w(gpui::relative(0.82))
            .rounded(unit(14.0))
            .bg(colors::USER_MESSAGE.to_hsla())
            .px(unit(15.0))
            .py(unit(10.0))
            .line_height(gpui::relative(1.6))
            .flex()
            .flex_col()
            .gap(unit(6.0))
            .child(render.text(0, Part::new(shown)));
        if is_foldable {
            let label = if expanded { "Show less" } else { "Show more" };
            let id = id.to_owned();
            let shell = shell.clone();
            bubble = bubble.child(
                div()
                    .id(("user-fold", seq))
                    .debug_selector(move || format!("session-user-fold-{seq}"))
                    .keyboard_control()
                    .role(Role::Button)
                    .aria_expanded(expanded)
                    .cursor_pointer()
                    .self_start()
                    .text_size(unit(12.0))
                    .text_color(colors::ACCENT_TEXT.to_hsla())
                    .hover(|style| style.text_color(colors::TEXT.to_hsla()))
                    .child(label)
                    .on_click(move |event, _, cx| {
                        drop(shell.update(cx, |shell, cx| {
                            if shell.click_selected_text(event) {
                                return;
                            }
                            if let Some(timeline) =
                                shell.workspace_shell.sessions.timelines.get_mut(&id)
                            {
                                timeline.toggle_user_expanded(row_id, seq);
                                shell.notify_messages(cx);
                            }
                        }));
                    }),
            );
        }
        div().flex().justify_end().child(bubble)
    }

    /// Renders a uniform work line group (single tool call or merged consecutive tools).
    pub(super) fn work_group_row(
        &self,
        ctx: WorkRowContext<'_>,
        seq: u64,
        group: &WorkGroupRow,
        opened_work: &std::collections::HashSet<String>,
        render: &mut RowRender<'_>,
    ) -> Div {
        let group_open = group.is_open(opened_work);
        let preparing = group.tools.iter().any(|tool| {
            tool.title.ends_with("render_view")
                && matches!(
                    tool.status,
                    super::timeline::ToolStatus::InProgress | super::timeline::ToolStatus::Pending
                )
        });
        let preparing_line = || {
            marked("preparing-view", seq)
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child("Preparing view…")
        };
        if preparing && group.tools.len() == 1 {
            return div().child(preparing_line());
        }
        if group.tools.len() == 1 {
            return self.single_work_item(
                ctx,
                WorkItemId::single(seq),
                &group.key,
                &group.tools[0],
                (group_open, 0),
                render,
            );
        }

        let (progress, active) = group.expand_anim.borrow_mut().value(
            group_open,
            render.now,
            render.reduce,
            TOOL_OUTPUT_DURATION,
        );
        if active {
            crate::ui::next_motion_frame(render.window);
        }

        let label = summarize_work_group(&group.summaries());
        let text_color = if label.danger {
            colors::DANGER
        } else {
            colors::TEXT_3
        };
        let right_color = if label.danger {
            colors::DANGER
        } else {
            colors::TEXT_MUTED
        };
        let key = group.key.clone();
        let session_id = ctx.id.to_owned();
        let shell_click = ctx.shell.clone();
        let accessible = if label.right.is_empty() {
            label.text.clone()
        } else {
            format!("{} · {}", label.text, label.right)
        };

        let header = div()
            .id(("work-group", seq))
            .debug_selector(move || format!("session-work-group-{seq}"))
            .keyboard_control()
            .role(Role::Button)
            .aria_label(accessible)
            .aria_expanded(group_open)
            .cursor_pointer()
            .h(unit(26.0))
            .px(unit(4.0))
            .rounded(unit(7.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(unit(10.0))
            .text_size(unit(12.5))
            .text_color(text_color.to_hsla())
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
            .on_click(move |event, _, cx| {
                drop(shell_click.update(cx, |shell, cx| {
                    if shell.click_selected_text(event) {
                        return;
                    }
                    if let Some(timeline) = shell
                        .workspace_shell
                        .sessions
                        .timelines
                        .get_mut(&session_id)
                    {
                        timeline.toggle_work_key(ctx.row_id, key.clone());
                        shell.notify_messages(cx);
                    }
                }));
            })
            .child(
                div()
                    .flex_1()
                    .min_w(unit(0.0))
                    .truncate()
                    .child(render.text(0, group.title_part(group_open))),
            )
            .when(!label.right.is_empty(), |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .font_family(self.fonts.mono.clone())
                        .font_features(crate::theme::mono_no_ligatures())
                        .text_size(unit(11.5))
                        .text_color(right_color.to_hsla())
                        .child(label.right),
                )
            });

        let mut container = div().flex().flex_col().gap(unit(4.0)).child(header);
        if progress > 0.0 {
            let mut part_offset = 1;
            let mut items_col = div().pl(unit(16.0)).flex().flex_col().gap(unit(4.0));
            for (item_ix, tool) in group.tools.iter().enumerate() {
                let item_key = format!("tool:{}", tool.id);
                let item_open = opened_work.contains(&item_key);
                items_col = items_col.child(self.single_work_item(
                    ctx,
                    WorkItemId::grouped(seq, item_ix),
                    &item_key,
                    tool,
                    (item_open, part_offset),
                    render,
                ));
                part_offset += tool.parts(item_open).len();
            }
            container = container.child(div().overflow_hidden().opacity(progress).child(items_col));
        }
        container.when(preparing, |group| group.child(preparing_line()))
    }

    fn single_work_item(
        &self,
        ctx: WorkRowContext<'_>,
        id: WorkItemId,
        key: &str,
        tool: &Tool,
        (expanded, part_base): (bool, usize),
        render: &mut RowRender<'_>,
    ) -> Div {
        let (box_anim, anim_active) = tool.output_anim.borrow_mut().value(
            expanded,
            render.now,
            render.reduce,
            TOOL_OUTPUT_DURATION,
        );
        if anim_active {
            crate::ui::next_motion_frame(render.window);
        }

        let label = summarize_work_group(&[tool.summary()]);
        let row_color = if label.danger {
            colors::DANGER
        } else {
            colors::TEXT_3
        };
        let key_owned = key.to_owned();
        let session_id = ctx.id.to_owned();
        let shell_click = ctx.shell.clone();
        let expandable = tool.has_expandable_body();
        let accessible = if label.right.is_empty() {
            label.text.clone()
        } else {
            format!("{} · {}", label.text, label.right)
        };

        let header = div()
            .id(id.element_id("tool"))
            .debug_selector(move || format!("session-tool-{}", id.label()))
            .h(unit(26.0))
            .px(unit(4.0))
            .rounded(unit(7.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(unit(10.0))
            .text_size(unit(12.5))
            .text_color(row_color.to_hsla())
            .role(if expandable {
                Role::Button
            } else {
                Role::Label
            })
            .aria_label(accessible)
            .when(expandable, |el| {
                el.keyboard_control()
                    .aria_expanded(expanded)
                    .cursor_pointer()
                    .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                    .on_click(move |event, _, cx| {
                        drop(shell_click.update(cx, |shell, cx| {
                            if shell.click_selected_text(event) {
                                return;
                            }
                            if let Some(timeline) = shell
                                .workspace_shell
                                .sessions
                                .timelines
                                .get_mut(&session_id)
                            {
                                timeline.toggle_work_key(ctx.row_id, key_owned.clone());
                                shell.notify_messages(cx);
                            }
                        }));
                    })
            })
            .child(
                div()
                    .flex_1()
                    .min_w(unit(0.0))
                    .truncate()
                    .child(render.text(part_base, tool.title_part(expanded))),
            )
            .when(!label.right.is_empty(), |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .font_family(self.fonts.mono.clone())
                        .font_features(crate::theme::mono_no_ligatures())
                        .text_size(unit(11.5))
                        .text_color(if label.danger {
                            colors::DANGER.to_hsla()
                        } else {
                            colors::TEXT_MUTED.to_hsla()
                        })
                        .child(label.right),
                )
            });

        let mut wrapper = div().flex().flex_col().gap(unit(4.0)).child(header);
        if box_anim > 0.0 && expandable {
            wrapper = wrapper.child(self.render_work_box(
                ctx,
                id,
                tool,
                (box_anim, label.danger, part_base + 1),
                render,
            ));
        }
        wrapper
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "line counts fit comfortably in f32 pixels"
    )]
    fn render_work_box(
        &self,
        ctx: WorkRowContext<'_>,
        id: WorkItemId,
        tool: &Tool,
        (box_anim, danger, mut next_part): (f32, bool, usize),
        render: &RowRender<'_>,
    ) -> gpui::Stateful<Div> {
        let blocks: Vec<_> = tool.body_blocks().collect();
        let has_blocks = !blocks.is_empty();
        let output_height: f32 = blocks
            .iter()
            .map(|block| BOX_CHROME_HEIGHT + OUTPUT_LINE_HEIGHT * block.len() as f32)
            .sum();
        let diff_height: f32 = tool
            .diffs
            .iter()
            .map(|diff| {
                let count = diff.preview.len().max(1);
                DIFF_HEADER_HEIGHT + DIFF_LINE_HEIGHT * count as f32 + 12.0
            })
            .sum();
        let natural_height = (output_height + diff_height).min(WORK_BOX_MAX_HEIGHT);
        let outer_list = ctx.list.clone();
        let inner_scroll = tool.scroll.clone();

        let mut inner = div()
            .id(id.element_id("tool-output-scroll"))
            .debug_selector(move || format!("session-tool-output-{}", id.label()))
            .keyboard_control()
            .h(unit(natural_height * box_anim))
            .w_full()
            .rounded(unit(10.0))
            .bg(colors::BG_WINDOW.to_hsla())
            .border_1()
            .border_color(colors::BORDER_CARD.to_hsla())
            .overflow_y_scroll()
            .track_scroll(&tool.scroll)
            .on_scroll(move |event: &ScrollEvent, window, _cx| {
                let delta = event
                    .delta
                    .pixel_delta(window.line_height(), inner_scroll.bounds().size);
                let max_y = inner_scroll.max_offset().y;
                let cur_y = inner_scroll.offset().y;
                let scrolling_up = delta.y > gpui::px(0.0);
                let scrolling_down = delta.y < gpui::px(0.0);
                let at_top = cur_y >= gpui::px(-0.5); // fixed-px: scroll boundary epsilon
                let at_bottom = max_y <= gpui::px(0.5) || cur_y <= -max_y + gpui::px(0.5); // fixed-px: scroll boundary epsilon
                if (scrolling_up && at_top) || (scrolling_down && at_bottom) {
                    outer_list.scroll_by(-delta.y);
                }
            });

        for output_lines in blocks {
            let output_color = if danger {
                colors::DANGER
            } else {
                colors::TEXT_2
            };
            inner = inner.child(
                div()
                    .px(unit(14.0))
                    .py(unit(9.0))
                    .font_family(self.fonts.mono.clone())
                    .font_features(crate::theme::mono_no_ligatures())
                    .text_size(unit(12.0))
                    .line_height(unit(OUTPUT_LINE_HEIGHT))
                    .text_color(output_color.to_hsla())
                    .children(output_lines.into_iter().map(|line| {
                        let part = next_part;
                        next_part += 1;
                        div().child(render.text(part, line))
                    })),
            );
        }

        for (diff_ix, diff) in tool.diffs.iter().enumerate() {
            let (block, updated_part) = self.render_work_diff(
                ctx,
                id,
                (diff_ix, diff, diff_ix > 0 || has_blocks),
                next_part,
                render,
            );
            next_part = updated_part;
            inner = inner.child(block);
        }

        inner
    }

    fn render_work_diff(
        &self,
        ctx: WorkRowContext<'_>,
        id: WorkItemId,
        (diff_ix, diff, has_top_border): (usize, &Diff, bool),
        mut next_part: usize,
        render: &RowRender<'_>,
    ) -> (gpui::Stateful<Div>, usize) {
        let diff_path = diff.path.to_string();
        let session_id = ctx.id.to_owned();
        let shell_open = ctx.shell.clone();
        let header_part = next_part;
        next_part += 1;

        let block = div()
            .id(format!("work-diff-{}-{diff_ix}", id.label()))
            .debug_selector(move || format!("session-work-diff-{}-{diff_ix}", id.label()))
            .when(has_top_border, |el| {
                el.border_t_1().border_color(colors::BORDER_FAINT.to_hsla())
            })
            .font_family(self.fonts.mono.clone())
            .font_features(crate::theme::mono_no_ligatures())
            .text_size(unit(12.0))
            .line_height(gpui::relative(1.8))
            .child(
                div()
                    .h(unit(DIFF_HEADER_HEIGHT))
                    .px(unit(14.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(unit(12.0))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child(
                        div()
                            .flex_1()
                            .min_w(unit(0.0))
                            .truncate()
                            .child(render.text(header_part, Part::new(diff.path.clone()))),
                    )
                    .child(
                        div()
                            .id(format!("open-full-diff-{}-{diff_ix}", id.label()))
                            .debug_selector(move || {
                                format!("session-open-full-diff-{}-{diff_ix}", id.label())
                            })
                            .keyboard_control()
                            .role(Role::Button)
                            .cursor_pointer()
                            .flex_shrink_0()
                            .font_family(self.fonts.ui.clone())
                            .text_size(unit(11.5))
                            .text_color(colors::TEXT_3.to_hsla())
                            .hover(|style| style.text_color(colors::TEXT.to_hsla()))
                            .child("Open full diff")
                            .on_click(move |event, _, cx| {
                                drop(shell_open.update(cx, |shell, cx: &mut Context<Self>| {
                                    if shell.click_selected_text(event) {
                                        return;
                                    }
                                    let tab = super::Tab::Diff {
                                        session: session_id.clone(),
                                        path: diff_path.clone(),
                                    };
                                    shell.change_workspace_tabs(cx, |model| model.open(tab));
                                    cx.notify();
                                }));
                            }),
                    ),
            )
            .children(diff.preview.iter().map(|line| {
                let (bg, fg, sign) = match line.kind {
                    DiffLineKind::Context => (colors::BG_WINDOW, colors::DIFF_CONTEXT_TEXT, " "),
                    DiffLineKind::Removed => {
                        (colors::DIFF_REMOVED_ROW, colors::DIFF_REMOVED_TEXT, "−")
                    }
                    DiffLineKind::Added => (colors::DIFF_ADDED_ROW, colors::DIFF_ADDED_TEXT, "+"),
                };
                let part = next_part;
                next_part += 1;
                div()
                    .px(unit(14.0))
                    .bg(bg.to_hsla())
                    .text_color(fg.to_hsla())
                    .flex()
                    .gap(unit(10.0))
                    .child(
                        div()
                            .w(unit(10.0))
                            .flex_shrink_0()
                            .text_color(colors::TEXT_MUTED.to_hsla())
                            .child(sign),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(unit(0.0))
                            .child(render.text(part, Part::new(line.text.clone()))),
                    )
            }));

        (block, next_part)
    }
}
