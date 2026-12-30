use super::*;

impl ZainoShell {
    fn open_changed_file(
        &mut self,
        editor: crate::editor::Editor,
        full: String,
        name: String,
        line: u32,
        cx: &mut Context<Self>,
    ) {
        let job = self
            .tokio_rt
            .spawn_blocking(move || editor.open(&full, Some(line)));
        cx.spawn(async move |this, cx| {
            let result = job.await;
            drop(this.update(cx, |shell, cx| match result {
                Ok(Ok(crate::editor::EditorLaunch::Opened)) => {
                    shell.show_toast(format!("Opened {name} in editor"), false, cx);
                }
                Ok(Ok(crate::editor::EditorLaunch::Url(url))) => {
                    cx.open_url(&url);
                    shell.show_toast(format!("Opened {name} in editor"), false, cx);
                }
                Ok(Err(e)) => shell.show_toast(e, true, cx),
                Err(e) => shell.show_toast(e.to_string(), true, cx),
            }));
        })
        .detach();
    }
}

impl ZainoShell {
    pub(super) fn diff_header(
        &self,
        file: &FileDiff,
        patch: &Patch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let drawer = &self.workspace_shell.drawer;
        let badge = badge(&file.file);
        let relative = &file.file.path;
        let (directory, basename) = relative.split_at(relative.rfind('/').map_or(0, |i| i + 1));
        let mut header = div()
            .debug_selector(|| "diff-header".into())
            .flex()
            .h(unit(44.0))
            .flex_shrink_0()
            .items_center()
            .gap(unit(12.0))
            .pl(unit(16.0))
            .pr(unit(12.0))
            .border_b_1()
            .border_color(colors::BORDER_FAINT.to_hsla())
            .child(
                div()
                    .debug_selector(|| "diff-badge".into())
                    .flex_shrink_0()
                    .rounded(unit(6.0))
                    .px(unit(8.0))
                    .py(unit(1.0))
                    .text_size(unit(11.0))
                    .text_color(badge.fg.to_hsla())
                    .bg(badge.bg.to_hsla())
                    .child(badge.name),
            )
            .child(
                div()
                    .flex()
                    .min_w(unit(0.0))
                    .text_size(unit(12.5))
                    .child(
                        div()
                            .id("diff-directory")
                            .debug_selector(|| "diff-directory".into())
                            .min_w(unit(0.0))
                            .truncate()
                            .text_color(colors::TEXT_MUTED.to_hsla())
                            .child(directory.to_owned()),
                    )
                    .child(
                        div()
                            .id("diff-basename")
                            .debug_selector(|| "diff-basename".into())
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .child(basename.to_owned()),
                    ),
            )
            .child(header_counts(&file.file))
            .child(div().flex_1());
        if patch.hunk_count > 1 {
            header = header.child(
                div()
                    .debug_selector(|| "diff-hunk-count".into())
                    .flex_shrink_0()
                    .text_size(unit(11.5))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(format!("{} hunks", patch.hunk_count)),
            );
        }
        let launcher = self.settings_page.read(cx).editor();
        let target = if file.file.status == DiffStatus::Deleted {
            Err("This file was deleted")
        } else {
            drawer
                .workspace
                .as_deref()
                .and_then(|id| self.workspace_shell.model.workspace(id))
                .ok_or("Workspace unavailable")
                .and_then(|workspace| launcher.file(&workspace.path, relative))
        };
        let editor = match target {
            Err(reason) => {
                shared_button("diff-editor-disabled", Button::Bordered, false, window, cx)
                    .debug_selector(|| "diff-editor-disabled".into())
                    .h(unit(28.0))
                    .px(unit(11.0))
                    .rounded(unit(9.0))
                    .opacity(0.45)
                    .text_color(colors::TEXT_BODY.to_hsla())
                    .tooltip(super::super::sync_tooltip(reason.into()))
                    .child("Open in editor ↗")
            }
            Ok(full) => {
                let name = relative.clone();
                let line = patch.first_change.max(1);
                shared_button("diff-editor", Button::Bordered, true, window, cx)
                    .debug_selector(|| "diff-editor".into())
                    .h(unit(28.0))
                    .px(unit(11.0))
                    .rounded(unit(9.0))
                    .text_color(colors::TEXT_BODY.to_hsla())
                    .child("Open in editor ↗")
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.open_changed_file(
                            launcher.clone(),
                            full.clone(),
                            name.clone(),
                            line,
                            cx,
                        );
                    }))
            }
        };
        header.child(editor)
    }

    pub(super) fn diff_area(
        &self,
        position: &Position,
        patch: &Arc<Patch>,
        rem: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let drawer = &self.workspace_shell.drawer;
        let top = position.scroll.borrow().logical_scroll_top().item_ix;
        let sticky = patch
            .rows
            .iter()
            .enumerate()
            .filter(|(index, _)| *index <= top)
            .rev()
            .find_map(|(_, row)| match row {
                Row::Separator(hunk) => Some(hunk),
                Row::Line(_) => None,
            });
        let patch_for_list = patch.clone();
        let weak = cx.weak_entity();
        let x = position.x;
        let selection = drawer.selection;
        let line_height = unit(20.0).to_pixels(rem);
        let gutter_width = unit(112.0).to_pixels(rem);
        let char_width = unit(8.0).to_pixels(rem);
        let width =
            px(f32::from(u16::try_from(patch.width).unwrap_or(u16::MAX)) * f32::from(char_width));
        let scroll = position.scroll.borrow().clone();
        let list = list(scroll, move |index, _, _| {
            let row = &patch_for_list.rows[index];
            diff_row(row, index, selection, x, &weak)
        })
        .size_full();
        let key = drawer.key.clone();
        let mut area = div()
            .relative()
            .flex_1()
            .min_h(unit(0.0))
            .on_scroll(cx.listener(move |shell, event: &gpui::ScrollEvent, _, cx| {
                let drawer = &mut shell.workspace_shell.drawer;
                let key = key.as_ref().or(drawer.key.as_ref());
                if let Some(pos) = key.and_then(|k| drawer.positions.get_mut(k)) {
                    let viewport = pos.scroll.borrow().viewport_bounds().size;
                    let delta = event.delta.pixel_delta(line_height, viewport);
                    let dx = if event.modifiers.shift && delta.x == px(0.0) {
                        delta.y
                    } else {
                        delta.x
                    };
                    pos.x = (pos.x - dx).clamp(
                        px(0.0),
                        (width + gutter_width - viewport.width).max(px(0.0)),
                    );
                    cx.notify();
                }
            }))
            .child(crate::ui::scrollbar::scrollbars_for(
                "patch",
                crate::ui::scrollbar::ScrollSource::Shifted {
                    list: position.scroll.borrow().clone(),
                    content_width: width + gutter_width,
                    x,
                },
                list,
            ));
        if let Some(hunk) = sticky {
            area = area.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .child(separator_view(hunk, true)),
            );
        }
        area
    }
}

fn diff_row(
    row: &Row,
    index: usize,
    selection: Option<(usize, usize)>,
    x: Pixels,
    weak: &gpui::WeakEntity<ZainoShell>,
) -> gpui::AnyElement {
    match row {
        Row::Separator(hunk) => separator_view(hunk, false).into_any_element(),
        Row::Line(line) => {
            let (sign, row_bg, fg, sign_color) = match line.kind {
                LineKind::Context => (
                    "",
                    colors::BG_SURFACE,
                    colors::DIFF_CONTEXT_TEXT,
                    colors::TEXT_MUTED,
                ),
                LineKind::Added => (
                    "+",
                    colors::DIFF_ADDED_ROW,
                    colors::DIFF_ADDED_TEXT,
                    colors::SUCCESS,
                ),
                LineKind::Removed => (
                    "−",
                    colors::DIFF_REMOVED_ROW,
                    colors::DIFF_REMOVED_TEXT,
                    colors::DANGER,
                ),
            };
            let selected = selection.is_some_and(|(a, b)| (a.min(b)..=a.max(b)).contains(&index));
            let number = |n: Option<u32>| {
                div()
                    .w(unit(44.0))
                    .flex_shrink_0()
                    .text_right()
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(n.map_or_else(String::new, |v| v.to_string()))
            };
            let select = weak.clone();
            let drag = weak.clone();
            let line_no = line.number;
            div()
                .id(("diff-line", line_no))
                .debug_selector(move || format!("diff-line-{line_no}"))
                .flex()
                .w_full()
                .h(unit(20.0))
                .line_height(unit(20.0))
                .whitespace_nowrap()
                .bg(if selected {
                    colors::BG_SELECTED.to_hsla()
                } else {
                    row_bg.to_hsla()
                })
                .text_color(fg.to_hsla())
                .child(
                    div()
                        .debug_selector(move || format!("diff-gutter-{line_no}"))
                        .flex()
                        .flex_shrink_0()
                        .child(number(line.old))
                        .child(number(line.new))
                        .child(
                            div()
                                .w(unit(24.0))
                                .flex_shrink_0()
                                .text_center()
                                .text_color(sign_color.to_hsla())
                                .child(sign),
                        ),
                )
                .child(
                    div().flex_1().min_w(unit(0.0)).overflow_hidden().child(
                        div()
                            .debug_selector(move || format!("diff-code-{line_no}"))
                            .relative()
                            .left(-x)
                            .child(line.code.clone()),
                    ),
                )
                .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                    drop(select.update(cx, |shell, cx| {
                        shell.workspace_shell.drawer.selection = Some((index, index));
                        cx.notify();
                    }));
                })
                .on_mouse_move(move |event: &gpui::MouseMoveEvent, _, cx| {
                    if event.dragging() {
                        drop(drag.update(cx, |shell, cx| {
                            if let Some((_, end)) = &mut shell.workspace_shell.drawer.selection {
                                *end = index;
                                cx.notify();
                            }
                        }));
                    }
                })
                .into_any_element()
        }
    }
}
