//! Agent message Markdown rendering, copy actions, and editor file links (`DESIGN.md` §17.1).

use std::rc::Rc;

use gpui::{
    ClipboardItem, ClipboardKind, Context, Div, InteractiveElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, div,
};

use super::timeline::{AgentBlockRow, AgentStreamState, Content, Row, Timeline};
use super::{RowRender, ZainoShell, marked};
use crate::model::agent_config::markdown::{FileRef, MarkdownBlock, parse_file_ref};
use crate::theme::{colors, unit};
use crate::ui::markdown::{
    MarkdownActions, MarkdownSelection, MarkdownStyle, markdown_block_top, render_standalone_block,
};
use crate::ui::selection::Part;

/// Returns the selectable plain-text [`Part`]s for an agent Markdown block, in visual order.
pub(super) fn block_parts(block: &MarkdownBlock) -> Vec<Part> {
    match block {
        MarkdownBlock::Heading { spans, .. }
        | MarkdownBlock::Paragraph(spans)
        | MarkdownBlock::ListItem { spans, .. } => {
            let text: String = spans.iter().map(|s| s.text.as_str()).collect();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![Part::new(text)]
            }
        }
        MarkdownBlock::CodeBlock { code, .. } => vec![Part::new(code.clone())],
        MarkdownBlock::Table { headers, rows } => {
            let mut parts =
                Vec::with_capacity(headers.len() + rows.iter().map(Vec::len).sum::<usize>());
            for cell in headers {
                let text: String = cell.iter().map(|s| s.text.as_str()).collect();
                parts.push(Part::new(text));
            }
            for row in rows {
                for cell in row {
                    let text: String = cell.iter().map(|s| s.text.as_str()).collect();
                    parts.push(Part::new(text));
                }
            }
            parts
        }
        MarkdownBlock::BlockQuote(blocks) => blocks.iter().flat_map(block_parts).collect(),
        MarkdownBlock::Rule => Vec::new(),
    }
}

/// Resolves a file link target through the shared [`crate::editor::Editor`] rules.
///
/// Rejects paths starting with `-`, invalid relative paths, and unmapped Docker paths.
pub(in crate::ui::shell::workspaces) fn resolve_file_link(
    editor: &crate::editor::Editor,
    workspace_path: Option<&str>,
    file_ref: &FileRef,
) -> Result<(String, String), &'static str> {
    let validated = parse_file_ref(&file_ref.path).ok_or("Invalid file path")?;
    if validated.path.starts_with('-') {
        return Err("Invalid file path");
    }
    let is_absolute = validated.path.starts_with('/')
        || validated.path.starts_with("\\\\")
        || matches!(
            validated.path.as_bytes(),
            [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic()
        );
    let resolved = if is_absolute {
        editor.path(&validated.path)?
    } else {
        let root = workspace_path.ok_or("Workspace unavailable")?;
        editor.file(root, &validated.path)?
    };
    let name = validated
        .path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&validated.path)
        .to_owned();
    Ok((resolved, name))
}

impl Timeline {
    pub(super) fn agent_message_raw(&self, msg_id: u64) -> Option<&str> {
        self.agent_stream
            .as_ref()
            .filter(|state| state.msg_id == msg_id)
            .map(|state| state.stream.raw())
            .or_else(|| self.agent_messages.get(&msg_id).map(String::as_str))
    }

    pub(super) fn finish_agent_stream(&mut self) {
        let Some(mut state) = self.agent_stream.take() else {
            return;
        };
        state.stream.finish();
        self.sync_agent_stream_rows(&mut state, false);
        self.agent_messages
            .insert(state.msg_id, state.stream.raw().to_owned());
    }

    pub(super) fn sync_agent_stream_rows(&mut self, state: &mut AgentStreamState, fresh: bool) {
        let finished = state.stream.finished();
        let new_finished = finished.len().saturating_sub(state.finished_rows);
        let open = state.stream.open_blocks();
        let total_needed = new_finished + open.len();
        let total_existing = state.open_count;
        let common = total_existing.min(total_needed);

        // Reuse existing open-tail row slots (and their Row IDs) in order so a
        // selection anchored on a streaming block stays on that block when it commits.
        let prev_is_list_at = |finished_idx: usize, open_idx: Option<usize>| -> bool {
            let absolute = open_idx.map_or(finished_idx, |oi| finished.len() + oi);
            if absolute == 0 {
                return false;
            }
            let prev_idx = absolute - 1;
            let prev_block = if prev_idx < finished.len() {
                &finished[prev_idx]
            } else {
                &open[prev_idx - finished.len()]
            };
            matches!(prev_block.as_ref(), MarkdownBlock::ListItem { .. })
        };
        for i in 0..common {
            let row_index = state.open_start + i;
            let block_index = state.finished_rows + i;
            let (block, prev_is_list) = if i < new_finished {
                (&finished[block_index], prev_is_list_at(block_index, None))
            } else {
                let oi = i - new_finished;
                (&open[oi], prev_is_list_at(block_index, Some(oi)))
            };
            self.rows[row_index].content = Content::AgentBlock(AgentBlockRow {
                msg_id: state.msg_id,
                block: std::sync::Arc::clone(block),
                block_index,
                is_first: block_index == 0,
                prev_is_list,
            });
        }
        if total_needed > total_existing {
            let insert_at = state.open_start + total_existing;
            let mut extra_rows = Vec::with_capacity(total_needed - total_existing);
            for i in total_existing..total_needed {
                let block_index = state.finished_rows + i;
                let (block, prev_is_list) = if i < new_finished {
                    (&finished[block_index], prev_is_list_at(block_index, None))
                } else {
                    let oi = i - new_finished;
                    (&open[oi], prev_is_list_at(block_index, Some(oi)))
                };
                self.next_row += 1;
                extra_rows.push(Row {
                    id: self.next_row,
                    seq: state.msg_seq,
                    content: Content::AgentBlock(AgentBlockRow {
                        msg_id: state.msg_id,
                        block: std::sync::Arc::clone(block),
                        block_index,
                        is_first: block_index == 0,
                        prev_is_list,
                    }),
                    fresh: std::cell::Cell::new(fresh && block_index == 0),
                    rise: std::cell::RefCell::new(super::motion::RiseState::default()),
                });
            }
            let extra_len = extra_rows.len();
            self.rows.splice(insert_at..insert_at, extra_rows);
            self.list.splice(insert_at..insert_at, extra_len);
        } else if total_needed < total_existing {
            let remove_start = state.open_start + total_needed;
            let remove_end = state.open_start + total_existing;
            self.rows.drain(remove_start..remove_end);
            self.list.splice(remove_start..remove_end, 0);
        }

        let remeasure_start = state.open_start;
        state.open_start += new_finished;
        state.finished_rows = finished.len();
        state.open_count = open.len();
        if total_needed > 0 {
            self.list
                .remeasure_items(remeasure_start..remeasure_start + total_needed);
        }
    }

    // Stream chunks into an incremental Markdown message so finished blocks keep their
    // parsed Arc and row slot while only the open tail is re-parsed and remeasured.
    pub(super) fn append_message(&mut self, text: &str, live: bool) {
        let continuing = self
            .agent_stream
            .as_ref()
            .is_some_and(|state| state.open_start + state.open_count == self.rows.len());
        let mut state = if continuing {
            match self.agent_stream.take() {
                Some(state) => state,
                None => return,
            }
        } else {
            self.finish_agent_stream();
            self.next_agent_msg += 1;
            AgentStreamState {
                msg_id: self.next_agent_msg,
                msg_seq: self.seq,
                stream: crate::model::agent_config::markdown_streaming::StreamingMarkdown::new(),
                finished_rows: 0,
                open_start: self.rows.len(),
                open_count: 0,
            }
        };
        state.stream.push(text);
        self.sync_agent_stream_rows(&mut state, live);
        self.agent_stream = Some(state);
    }
}

impl ZainoShell {
    pub(super) fn open_agent_file_link(
        &mut self,
        session_id: &str,
        file_ref: &FileRef,
        cx: &mut Context<Self>,
    ) {
        let editor = self.settings_page.read(cx).editor();
        let workspace_path = self
            .workspace_shell
            .model
            .session(session_id)
            .and_then(|session| self.workspace_shell.model.workspace(&session.workspace_id))
            .map(|workspace| workspace.path.clone());
        let (full, name) = match resolve_file_link(&editor, workspace_path.as_deref(), file_ref) {
            Ok(target) => target,
            Err(reason) => {
                self.show_toast(reason, true, cx);
                return;
            }
        };
        let line = file_ref.line;
        let job = self
            .tokio_rt
            .spawn_blocking(move || editor.open(&full, line));
        cx.spawn(async move |this, cx| {
            let result = job.await;
            drop(this.update(cx, |shell, cx| match result {
                Ok(Ok(())) => shell.show_toast(format!("Opened {name} in editor"), false, cx),
                Ok(Err(e)) => shell.show_toast(e, true, cx),
                Err(e) => shell.show_toast(e.to_string(), true, cx),
            }));
        })
        .detach();
    }

    pub(super) fn render_agent_block(
        &self,
        id: &str,
        seq: u64,
        block_row: &AgentBlockRow,
        shell: &WeakEntity<Self>,
        render: &RowRender<'_>,
    ) -> Div {
        #[cfg(all(test, debug_assertions))]
        crate::ui::redraw_budget::MESSAGE_BYTES
            .with(|bytes| bytes.set(bytes.get() + block_row.block.plain_text().len()));

        let session_id = id.to_owned();
        let file_shell = shell.clone();
        let can_shell = shell.clone();
        let actions = MarkdownActions {
            on_file_link: Some(Rc::new(move |file_ref, _, cx| {
                drop(file_shell.update(cx, |shell, cx| {
                    shell.open_agent_file_link(&session_id, &file_ref, cx);
                }));
            })),
            on_copy_code: Some(Rc::new(|code, _, cx| {
                cx.write_clipboard(ClipboardKind::Standard, ClipboardItem::new_string(code));
            })),
            can_open_link: Some(Rc::new(move |event, cx| {
                can_shell
                    .upgrade()
                    .is_some_and(|shell| !shell.read(cx).click_selected_text(event))
            })),
        };
        let selection = MarkdownSelection {
            row: render.row,
            selection: render.selection,
            painted: render.painted.clone(),
        };
        let id_prefix = format!("agent-{}-{}", block_row.msg_id, block_row.block_index);
        let top = if block_row.is_first {
            0.0
        } else {
            markdown_block_top(&block_row.block, block_row.prev_is_list)
        };
        let content = render_standalone_block(
            &block_row.block,
            &id_prefix,
            block_row.block_index,
            top,
            &self.fonts,
            MarkdownStyle::agent_message(),
            Some(&selection),
            &actions,
        );
        let group_name = SharedString::from(format!("agent-msg-{}", block_row.msg_id));
        let mut container = marked("agent", seq)
            .relative()
            .w_full()
            .group(group_name.clone())
            .child(content);
        if block_row.is_first {
            let copy_shell = shell.clone();
            let copy_session = id.to_owned();
            let msg_id = block_row.msg_id;
            container = container.child(
                div()
                    .id(SharedString::from(format!("copy-msg-{msg_id}")))
                    .debug_selector(move || format!("session-copy-message-{seq}"))
                    .absolute()
                    .top(unit(-2.0))
                    .right(unit(0.0))
                    .px(unit(6.0))
                    .py(unit(2.0))
                    .rounded(unit(6.0))
                    .bg(colors::BG_SURFACE.to_hsla())
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .hover(|s| s.text_color(colors::TEXT.to_hsla()))
                    .opacity(0.0)
                    .group_hover(group_name, |s| s.opacity(1.0))
                    .cursor_pointer()
                    .child("Copy message")
                    .on_click(move |_, _, cx| {
                        drop(copy_shell.update(cx, |shell, cx| {
                            if let Some(raw) = shell
                                .workspace_shell
                                .sessions
                                .timelines
                                .get(&copy_session)
                                .and_then(|timeline| timeline.agent_message_raw(msg_id))
                            {
                                cx.write_clipboard(
                                    ClipboardKind::Standard,
                                    ClipboardItem::new_string(raw.to_owned()),
                                );
                            }
                        }));
                    }),
            );
        }
        div().child(container)
    }
}
