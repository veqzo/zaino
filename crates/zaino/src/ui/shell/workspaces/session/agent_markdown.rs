//! Agent message Markdown rendering, copy actions, and editor file links (`DESIGN.md` §17.1).

use std::rc::Rc;

use gpui::{
    ClipboardItem, ClipboardKind, Context, Div, InteractiveElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, div,
};

use super::timeline::{AgentBlockRow, AgentMessageState, AgentParseJob, Content, Row, Timeline};
use super::{RowRender, ZainoShell, marked};
use crate::model::agent_config::markdown::{FileRef, MarkdownBlock, parse_file_ref};
use crate::model::agent_config::markdown_streaming::{MarkdownParseRequest, MarkdownParseResult};
use crate::theme::{colors, unit};
pub(super) use crate::ui::markdown::block_parts;
use crate::ui::markdown::{
    MarkdownActions, MarkdownSelection, MarkdownStyle, markdown_block_top, render_standalone_block,
};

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

/// Returns whether a resolved link target stays inside the Workspace root.
///
/// Resolves the Workspace root through the same editor path rules and compares whole
/// path parts, so sibling prefixes like `/work/zaino-other` stay outside `/work/zaino`.
pub(in crate::ui::shell::workspaces) fn is_inside_workspace(
    editor: &crate::editor::Editor,
    workspace_path: Option<&str>,
    resolved: &str,
) -> bool {
    let Some(root) = workspace_path.and_then(|root| editor.path(root).ok()) else {
        return false;
    };
    let root_parts: Vec<_> = path_parts(&root).collect();
    let target_parts: Vec<_> = path_parts(resolved).collect();
    if root_parts.is_empty() {
        return resolved.starts_with('/') || resolved.starts_with('\\');
    }
    target_parts.len() >= root_parts.len()
        && root_parts
            .iter()
            .zip(&target_parts)
            .all(|(root, target)| path_parts_equal(root, target))
}

fn path_parts(path: &str) -> impl Iterator<Item = &str> {
    path.split(['/', '\\']).filter(|part| !part.is_empty())
}

fn path_parts_equal(left: &str, right: &str) -> bool {
    if cfg!(windows) {
        left.eq_ignore_ascii_case(right)
    } else {
        left == right
    }
}

impl Timeline {
    pub(super) fn message_text(&self, seq: u64) -> Option<String> {
        let index = self.rows.iter().position(|row| row.seq == seq)?;
        let boundary = |row: &Row| {
            matches!(
                row.content,
                Content::User(_) | Content::QueuedFailure(_) | Content::ChildResult(_)
            )
        };
        let start = self.rows[..index]
            .iter()
            .rposition(boundary)
            .map_or(0, |i| i + 1);
        let mut parts = Vec::new();
        let mut has_view = false;
        for row in self.rows[start..].iter().take_while(|row| !boundary(row)) {
            match &row.content {
                Content::AgentBlock(block) if block.is_first => {
                    parts.push(self.agent_message_raw(block.msg_id)?.to_owned());
                }
                Content::View(super::rich_view::ViewRow::Ready(view, _)) => {
                    has_view = true;
                    parts.push(view.text());
                }
                _ => {}
            }
        }
        if !has_view && let Content::AgentBlock(block) = &self.rows[index].content {
            return self.agent_message_raw(block.msg_id).map(str::to_owned);
        }
        Some(parts.join("\n"))
    }

    pub(super) fn agent_message_raw(&self, msg_id: u64) -> Option<&str> {
        self.agent_messages
            .get(&msg_id)
            .map(|state| state.raw.as_str())
    }

    fn mark_agent_msg_dirty(&mut self, msg_id: u64) {
        if !self.dirty_agent_msgs.contains(&msg_id) {
            self.dirty_agent_msgs.push(msg_id);
        }
    }

    pub(super) fn finish_agent_stream(&mut self) {
        let Some(msg_id) = self.active_agent_msg.take() else {
            return;
        };
        let Some(state) = self.agent_messages.get_mut(&msg_id) else {
            return;
        };
        if state.finished {
            return;
        }
        state.finished = true;
        state.revision += 1;
        self.mark_agent_msg_dirty(msg_id);
    }

    /// Starts at most one background parse job per dirty message.
    pub(super) fn take_agent_parse_jobs(&mut self) -> Vec<AgentParseJob> {
        let dirty = std::mem::take(&mut self.dirty_agent_msgs);
        let mut jobs = Vec::new();
        for msg_id in dirty {
            if let Some(job) = self.build_parse_job(msg_id) {
                jobs.push(job);
            }
        }
        jobs
    }

    fn build_parse_job(&mut self, msg_id: u64) -> Option<AgentParseJob> {
        let state = self.agent_messages.get_mut(&msg_id)?;
        if state.in_flight_revision.is_some() || state.revision == state.parsed_revision {
            return None;
        }
        let raw_tail = state.raw[state.committed_bytes..].to_owned();
        let revision = state.revision;
        let finish = state.finished;
        state.in_flight_revision = Some(revision);
        #[cfg(test)]
        {
            state.parse_jobs += 1;
            state.parsed_bytes += raw_tail.len();
        }
        Some(AgentParseJob {
            generation: std::sync::Arc::clone(&self.generation),
            msg_id,
            request: MarkdownParseRequest {
                raw_tail,
                finish,
                revision,
            },
        })
    }

    /// Applies a completed background parse result to its message by `msg_id`.
    ///
    /// Drops stale results (wrong generation, archived message, or outdated revision)
    /// and chains one follow-up job if newer text or `finish` arrived while in flight.
    pub(super) fn apply_agent_parse_result(
        &mut self,
        generation: &std::sync::Arc<()>,
        msg_id: u64,
        result: MarkdownParseResult,
    ) -> (bool, Option<AgentParseJob>) {
        if !std::sync::Arc::ptr_eq(&self.generation, generation) {
            return (false, None);
        }
        let Some(state) = self.agent_messages.get_mut(&msg_id) else {
            return (false, None);
        };
        if result.revision <= state.parsed_revision
            || state.in_flight_revision != Some(result.revision)
        {
            return (false, None);
        }
        state.in_flight_revision = None;
        state.parsed_revision = result.revision;
        state.committed_bytes += result.committed_bytes;
        let prev_finished = state.finished_blocks.len();
        state.finished_blocks.extend(result.new_finished);
        state.open_blocks = result.open_blocks;
        self.sync_agent_message_rows(msg_id, prev_finished);
        let next_job = self.build_parse_job(msg_id);
        (true, next_job)
    }

    fn message_row_range(&self, msg_id: u64) -> Option<std::ops::Range<usize>> {
        let msg_seq = self.agent_messages.get(&msg_id)?.msg_seq;
        // Rows are ordered by non-decreasing `seq`, so binary search finds the message start.
        let start = self.rows.partition_point(|row| {
            #[cfg(test)]
            self.row_visits.set(self.row_visits.get() + 1);
            row.seq < msg_seq
        });
        let len = self.rows[start..]
            .iter()
            .take_while(|row| {
                #[cfg(test)]
                self.row_visits.set(self.row_visits.get() + 1);
                matches!(&row.content, Content::AgentBlock(block) if block.msg_id == msg_id)
            })
            .count();
        (len > 0).then_some(start..start + len)
    }

    fn sync_agent_message_rows(&mut self, msg_id: u64, prev_finished: usize) {
        let Some(range) = self.message_row_range(msg_id) else {
            return;
        };
        let Some(state) = self.agent_messages.get(&msg_id) else {
            return;
        };
        let finished = &state.finished_blocks;
        let open = &state.open_blocks;
        let total_blocks = finished.len() + open.len();
        let is_finished = state.finished;
        let msg_seq = state.msg_seq;
        let fresh = state.fresh;

        if total_blocks == 0 {
            if is_finished {
                self.rows.drain(range.clone());
                self.list.splice(range, 0);
            }
            return;
        }

        let start = range.start;
        let total_existing = range.len();
        let common = total_existing.min(total_blocks);
        let prev_is_list_at = |block_index: usize| -> bool {
            if block_index == 0 {
                return false;
            }
            let prev = block_index - 1;
            let prev_block = if prev < finished.len() {
                &finished[prev]
            } else {
                &open[prev - finished.len()]
            };
            matches!(prev_block.as_ref(), MarkdownBlock::ListItem { .. })
        };
        let block_at = |block_index: usize| -> std::sync::Arc<MarkdownBlock> {
            if block_index < finished.len() {
                std::sync::Arc::clone(&finished[block_index])
            } else {
                std::sync::Arc::clone(&open[block_index - finished.len()])
            }
        };

        // Keep already-committed row slots and their Arc untouched so selection and layout stay stable.
        let update_from = prev_finished.min(common);
        for i in update_from..common {
            let row_index = start + i;
            self.rows[row_index].content = Content::AgentBlock(AgentBlockRow {
                msg_id,
                block: block_at(i),
                block_index: i,
                is_first: i == 0,
                prev_is_list: prev_is_list_at(i),
            });
        }
        if total_blocks > total_existing {
            let insert_at = start + total_existing;
            let mut extra_rows = Vec::with_capacity(total_blocks - total_existing);
            for i in total_existing..total_blocks {
                self.next_row += 1;
                extra_rows.push(Row {
                    id: self.next_row,
                    seq: msg_seq,
                    content: Content::AgentBlock(AgentBlockRow {
                        msg_id,
                        block: block_at(i),
                        block_index: i,
                        is_first: i == 0,
                        prev_is_list: prev_is_list_at(i),
                    }),
                    fresh: std::cell::Cell::new(fresh && i == 0),
                    rise: std::cell::RefCell::new(super::motion::RiseState::default()),
                });
            }
            let extra_len = extra_rows.len();
            self.rows.splice(insert_at..insert_at, extra_rows);
            self.list.splice(insert_at..insert_at, extra_len);
        } else if total_blocks < total_existing {
            let remove_start = start + total_blocks;
            let remove_end = start + total_existing;
            self.rows.drain(remove_start..remove_end);
            self.list.splice(remove_start..remove_end, 0);
        }

        let remeasure_start = start + prev_finished.min(total_blocks);
        let remeasure_end = start + total_blocks;
        if remeasure_start < remeasure_end {
            self.list.remeasure_items(remeasure_start..remeasure_end);
        }
    }

    // Reserve the message's row position and accumulate raw text immediately;
    // Markdown parsing runs off the UI thread via `take_agent_parse_jobs`.
    pub(super) fn append_message(&mut self, text: &str, live: bool) {
        let continuing = self.active_agent_msg.is_some_and(|msg_id| {
            self.rows.last().is_some_and(
                |row| matches!(&row.content, Content::AgentBlock(block) if block.msg_id == msg_id),
            )
        });
        let msg_id = if continuing {
            match self.active_agent_msg {
                Some(msg_id) => msg_id,
                None => return,
            }
        } else {
            self.finish_agent_stream();
            self.next_agent_msg += 1;
            let msg_id = self.next_agent_msg;
            let index = self.rows.len();
            self.next_row += 1;
            self.rows.push(Row {
                id: self.next_row,
                seq: self.seq,
                content: Content::AgentBlock(AgentBlockRow {
                    msg_id,
                    block: std::sync::Arc::new(MarkdownBlock::Paragraph(Vec::new())),
                    block_index: 0,
                    is_first: true,
                    prev_is_list: false,
                }),
                fresh: std::cell::Cell::new(live),
                rise: std::cell::RefCell::new(super::motion::RiseState::default()),
            });
            self.list.splice(index..index, 1);
            self.agent_messages.insert(
                msg_id,
                AgentMessageState {
                    msg_seq: self.seq,
                    raw: String::new(),
                    finished: false,
                    committed_bytes: 0,
                    finished_blocks: Vec::new(),
                    open_blocks: Vec::new(),
                    fresh: live,
                    revision: 0,
                    parsed_revision: 0,
                    in_flight_revision: None,
                    #[cfg(test)]
                    parse_jobs: 0,
                    #[cfg(test)]
                    parsed_bytes: 0,
                },
            );
            self.active_agent_msg = Some(msg_id);
            msg_id
        };
        if let Some(state) = self.agent_messages.get_mut(&msg_id) {
            state.raw.push_str(text);
            state.revision += 1;
            self.mark_agent_msg_dirty(msg_id);
        }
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
            .session_record(session_id)
            .and_then(|session| self.workspace_shell.model.workspace(&session.workspace_id))
            .map(|workspace| workspace.path.clone());
        let (full, name) = match resolve_file_link(&editor, workspace_path.as_deref(), file_ref) {
            Ok(target) => target,
            Err(reason) => {
                self.show_toast(reason, true, cx);
                return;
            }
        };
        let outside = !is_inside_workspace(&editor, workspace_path.as_deref(), &full);
        let opened = if outside {
            format!("Opened {full} (outside the Workspace)")
        } else {
            format!("Opened {name} in editor")
        };
        let line = file_ref.line;
        let job = self
            .tokio_rt
            .spawn_blocking(move || editor.open(&full, line));
        cx.spawn(async move |this, cx| {
            let result = job.await;
            drop(this.update(cx, |shell, cx| match result {
                Ok(Ok(crate::editor::EditorLaunch::Opened)) => {
                    shell.show_toast(opened, false, cx);
                }
                Ok(Ok(crate::editor::EditorLaunch::Url(url))) => {
                    cx.open_url(&url);
                    shell.show_toast(opened, false, cx);
                }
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
        let workspace_path = self
            .workspace_shell
            .model
            .session_record(id)
            .and_then(|session| self.workspace_shell.model.workspace(&session.workspace_id))
            .map(|workspace| workspace.path.clone());
        let settings_page = self.settings_page.clone();
        let label_workspace = workspace_path;
        let file_shell = shell.clone();
        let can_shell = shell.clone();
        let actions = MarkdownActions {
            on_file_link: Some(Rc::new(move |file_ref, _, cx| {
                drop(file_shell.update(cx, |shell, cx| {
                    shell.open_agent_file_link(&session_id, &file_ref, cx);
                }));
            })),
            file_link_label: Some(Rc::new(move |file_ref, cx| {
                let editor = settings_page.read(cx).editor();
                let (full, _) =
                    resolve_file_link(&editor, label_workspace.as_deref(), file_ref).ok()?;
                (!is_inside_workspace(&editor, label_workspace.as_deref(), &full)).then_some(full)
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
                                .and_then(|timeline| timeline.message_text(seq))
                            {
                                cx.write_clipboard(
                                    ClipboardKind::Standard,
                                    ClipboardItem::new_string(raw),
                                );
                            }
                        }));
                    }),
            );
        }
        div().child(container)
    }
}
