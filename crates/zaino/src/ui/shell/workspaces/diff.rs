use zaino_protocol::DiffStatus;

struct Line {
    old: Option<u32>,
    new: Option<u32>,
    code: String,
}

#[derive(Default)]
struct Patch {
    lines: Vec<Line>,
    hunks: Vec<(usize, String)>,
    first_change: u32,
    width: usize,
}

impl Patch {
    fn parse(text: &str, status: DiffStatus) -> Self {
        let mut patch = Self::default();
        let mut old = 1u32;
        let mut new = 1u32;
        let mut started = false;
        for row in text.lines() {
            if let Some(header) = row.strip_prefix("@@ -") {
                let mut ranges = header.split_whitespace();
                let mut number = || {
                    ranges
                        .next()?
                        .trim_start_matches('+')
                        .split(',')
                        .next()?
                        .parse::<u32>()
                        .ok()
                };
                let (Some(left), Some(right)) = (number(), number()) else {
                    continue;
                };
                let skipped = left.saturating_sub(old);
                old = left;
                new = right;
                started = true;
                if !matches!(status, DiffStatus::Added | DiffStatus::Deleted) {
                    let title = format!("{row}    {skipped} unchanged lines above");
                    if !patch.hunks.is_empty() {
                        patch.lines.push(Line {
                            old: None,
                            new: None,
                            code: title.clone(),
                        });
                    }
                    patch.hunks.push((patch.lines.len(), title));
                }
                continue;
            }
            if !started {
                continue;
            }
            let Some(sign @ (b'+' | b'-' | b' ')) = row.as_bytes().first().copied() else {
                continue;
            };
            if sign != b' ' && patch.first_change == 0 {
                patch.first_change = new.max(1);
            }
            let code = row[1..].to_owned();
            patch.width = patch.width.max(code.len());
            patch.lines.push(Line {
                old: (sign != b'+').then_some(old),
                new: (sign != b'-').then_some(new),
                code,
            });
            old = old.saturating_add(u32::from(sign != b'+'));
            new = new.saturating_add(u32::from(sign != b'-'));
        }
        patch
    }

    fn copy(&self, a: usize, b: usize) -> String {
        self.lines[a.min(b)..=a.max(b)]
            .iter()
            .filter(|l| l.old.is_some() || l.new.is_some())
            .map(|l| l.code.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

use super::{Tab, ZainoShell};
use crate::theme::colors;
use crate::ui::KeyboardControl as _;
use gpui::{
    Context, Div, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, UniformListScrollHandle, div, px, uniform_list,
};
use std::collections::BTreeMap;
use std::sync::Arc;
use zaino_protocol::{DiffFile, FileDiff, FileDiffParams, WorkspaceDiffParams};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Panel {
    Effective,
    Diff,
}

#[derive(Default)]
struct Position {
    scroll: UniformListScrollHandle,
    x: gpui::Pixels,
}

type Key = (String, String, String);

#[derive(Default)]
enum Preview {
    #[default]
    Loading,
    Unchanged,
    Failed(String),
    Unavailable(String),
    Ready(Arc<FileDiff>, Arc<Patch>),
}

#[derive(Default)]
pub(super) struct Drawer {
    panel: Option<Panel>,
    workspace: Option<String>,
    files: Option<Result<Vec<DiffFile>, String>>,
    refresh_task: Option<gpui::Task<()>>,
    key: Option<Key>,
    patch: Preview,
    positions: BTreeMap<Key, Position>,
    selection: Option<(usize, usize)>,
}

impl ZainoShell {
    pub(super) fn watch_diff(&mut self, cx: &mut Context<Self>) {
        // The composer needs counts with the drawer closed. Other routes
        // show neither the composer nor the active Workspace diff tab.
        if self.state.route != crate::model::NavRoute::Workspace {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let model = &self.workspace_shell.model;
        let drawer = &mut self.workspace_shell.drawer;
        let active = model.active();
        let workspace = active
            .and_then(Tab::session_id)
            .and_then(|id| model.session(id))
            .map(|s| s.workspace_id.clone());
        if drawer.workspace != workspace {
            drawer.files = None;
            drawer.workspace.clone_from(&workspace);
        }
        let key = match (model.current(), active) {
            (Some(set), Some(Tab::Diff { session, path })) => {
                Some((set.to_owned(), session.clone(), path.clone()))
            }
            _ => None,
        };
        drawer.positions.retain(|(set, id, path), _| {
            model.session(id).is_some()
                && (Some(set.as_str()) != model.current()
                    || model.tabs().iter().any(
                        |tab| matches!(tab,Tab::Diff{session,path:p} if id==session && path==p),
                    ))
        });
        if drawer.key != key {
            drawer.patch = Preview::Loading;
            drawer.selection = None;
            drawer.key.clone_from(&key);
        }
        let Some(workspace_id) = workspace else {
            drawer.panel = None;
            return;
        };
        // One refresh owns both calls. Keep the current preview visible while it runs.
        if drawer.refresh_task.is_some() {
            return;
        }
        let previous = match &drawer.patch {
            Preview::Ready(file, patch) => Some((file.clone(), patch.clone())),
            _ => None,
        };
        let path = key.as_ref().map(|k| k.2.clone());
        if let Some(k) = &key {
            drawer.positions.entry(k.clone()).or_default();
        }
        let target = workspace_id.clone();
        let runtime = self.tokio_rt.clone();
        let summaries = client.clone();
        let list = runtime.spawn(async move {
            summaries
                .workspace_diff(WorkspaceDiffParams {
                    workspace_id: target,
                })
                .await
                .map_err(|e| e.to_string())
        });
        drawer.refresh_task = Some(cx.spawn(async move |this, cx| {
            let result = list.await.unwrap_or_else(|e| Err(e.to_string()));
            // The user can leave the tab while Git enumerates files.
            let visible = this.update(cx, |shell, cx| {
                let drawer = &mut shell.workspace_shell.drawer;
                if shell.state.route != crate::model::NavRoute::Workspace
                    || drawer.key != key
                    || drawer.workspace.as_ref() != Some(&workspace_id)
                {
                    drawer.refresh_task = None;
                    shell.watch_diff(cx);
                    return false;
                }
                true
            });
            if !matches!(visible, Ok(true)) {
                return;
            }
            let target = workspace_id.clone();
            let job = runtime.spawn(async move {
                let files = result?;
                let active = files.iter().find(|f| Some(&f.path) == path.as_ref());
                let preview = if let Some(reason) = active.and_then(|f| f.unavailable.as_ref()) {
                    Preview::Unavailable(reason.clone())
                } else if let Some((old, parsed)) = &previous
                    && let Some(revision) = active.and_then(|f| f.revision)
                    && old.file.revision == Some(revision)
                {
                    Preview::Ready(old.clone(), parsed.clone())
                } else if let Some(file) = active {
                    let path = file.path.clone();
                    match client
                        .file_diff(FileDiffParams {
                            workspace_id: target,
                            path,
                        })
                        .await
                    {
                        Ok(file) => tokio::task::spawn_blocking(move || {
                            // Counts alone cannot identify edits. Compare the source off the UI thread.
                            let rows = match previous {
                                Some((old, parsed))
                                    if old.patch == file.patch
                                        && old.file.status == file.file.status =>
                                {
                                    parsed
                                }
                                _ => Arc::new(Patch::parse(&file.patch, file.file.status)),
                            };
                            Preview::Ready(Arc::new(file), rows)
                        })
                        .await
                        .map_err(|e| e.to_string())?,
                        Err(e) => Preview::Failed(format!("Patch unavailable. {e}")),
                    }
                } else {
                    Preview::Unchanged
                };
                Ok::<_, String>((files, preview))
            });
            let result = job.await.unwrap_or_else(|e| Err(e.to_string()));
            drop(this.update(cx, |shell, cx| {
                let drawer = &mut shell.workspace_shell.drawer;
                drawer.refresh_task = None;
                if drawer.key != key || drawer.workspace.as_ref() != Some(&workspace_id) {
                    shell.watch_diff(cx);
                    return;
                }
                let (files, preview) = match result {
                    Ok((files, preview)) => (Ok(files), preview),
                    Err(e) => (Err(e.clone()), Preview::Failed(e)),
                };
                let same = match (&drawer.patch, &preview) {
                    (Preview::Ready(_, old), Preview::Ready(_, new)) => Arc::ptr_eq(old, new),
                    _ => false,
                };
                if !same {
                    drawer.selection = None;
                }
                drawer.files = Some(files);
                drawer.patch = preview;
                cx.notify();
            }));
        }));
    }

    pub(in crate::ui::shell) fn toggle_panel(&mut self, cx: &mut Context<Self>) {
        let drawer = &mut self.workspace_shell.drawer;
        drawer.panel = if drawer.panel.is_some() {
            None
        } else if drawer.key.is_some() {
            Some(Panel::Diff)
        } else {
            Some(Panel::Effective)
        };
        cx.notify();
    }

    pub(super) fn panel_button(&self, cx: &Context<Self>) -> Option<gpui::Stateful<Div>> {
        (self.state.route == crate::model::NavRoute::Workspace
            && self.workspace_shell.drawer.workspace.is_some())
        .then(|| {
            button("panel-toggle", "Panel")
                .on_click(cx.listener(|shell, _, _, cx| shell.toggle_panel(cx)))
        })
    }

    pub(super) fn diff_pill(&self, cx: &Context<Self>) -> Option<gpui::Stateful<Div>> {
        let files = self.workspace_shell.drawer.files.as_ref()?.as_ref().ok()?;
        if files.is_empty() {
            return None;
        }
        let (added, removed) = files.iter().fold((0, 0), |(a, r), f| {
            (
                a + f.added.unwrap_or_default(),
                r + f.removed.unwrap_or_default(),
            )
        });
        let suffix = if files.iter().any(|f| f.unavailable.is_some()) {
            " (partial)"
        } else {
            ""
        };
        Some(
            button("diff-pill", &format!("+{added} −{removed}{suffix}")).on_click(cx.listener(
                |shell, _, _, cx| {
                    shell.workspace_shell.drawer.panel = Some(Panel::Diff);
                    cx.notify();
                },
            )),
        )
    }

    pub(super) fn drawer(&self, cx: &Context<Self>) -> Option<Div> {
        let drawer = &self.workspace_shell.drawer;
        let panel = drawer.panel?;
        let mut body = div()
            .flex()
            .flex_col()
            .w(px(272.))
            .h_full()
            .flex_shrink_0()
            .border_l_1()
            .border_color(colors::BORDER_FAINT.to_hsla())
            .p(px(8.))
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .gap(px(6.))
                    .child(
                        button("effective-panel", "Effective config").on_click(cx.listener(
                            |shell, _, _, cx| {
                                shell.workspace_shell.drawer.panel = Some(Panel::Effective);
                                cx.notify();
                            },
                        )),
                    )
                    .child(button("diff-panel", "Diff").on_click(cx.listener(
                        |shell, _, _, cx| {
                            shell.workspace_shell.drawer.panel = Some(Panel::Diff);
                            cx.notify();
                        },
                    ))),
            );
        if panel == Panel::Effective {
            return Some(body.child(self.session_config_panel()));
        }
        let files = match &drawer.files {
            None => return Some(body.child("Loading…")),
            Some(Err(e)) => return Some(body.child(e.clone()).child(Self::retry_diff(cx))),
            Some(Ok(files)) => files,
        };
        if files.is_empty() {
            return Some(body.child("No changes yet"));
        }
        let session = self.workspace_shell.model.active()?.session_id()?;
        body = body.child(
            div()
                .text_size(px(12.))
                .text_color(colors::TEXT_3.to_hsla())
                .child(format!(
                    "{} {} changed",
                    files.len(),
                    if files.len() == 1 { "file" } else { "files" }
                )),
        );
        let mut list = div().id("diff-files").flex_1().overflow_y_scroll();
        for (i, file) in files.iter().enumerate() {
            let tab = Tab::Diff {
                session: session.into(),
                path: file.path.clone(),
            };
            let selected = self.workspace_shell.model.active() == Some(&tab);
            let (dir, name) = file.path.rsplit_once('/').unwrap_or(("", &file.path));
            let (letter, _, color) = badge(file);
            list = list.child(
                div()
                    .id(("diff-file", i))
                    .debug_selector(|| format!("diff-file-{i}"))
                    .keyboard_control()
                    .flex()
                    .items_center()
                    .h(px(40.))
                    .gap(px(9.))
                    .px(px(8.))
                    .rounded(px(9.))
                    .cursor_pointer()
                    .font_family(self.fonts.mono.clone())
                    .text_size(px(11.))
                    .bg(if selected {
                        colors::BG_SELECTED
                    } else {
                        colors::BG_SURFACE
                    }
                    .to_hsla())
                    .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                    .child(div().w(px(12.)).text_color(color).child(letter))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_size(px(11.5)).child(name.to_owned()))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(10.))
                                    .text_color(colors::TEXT_3.to_hsla())
                                    .child(dir.to_owned()),
                            ),
                    )
                    .child(counts(file))
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.change_workspace_tabs(cx, |model| model.open(tab.clone()));
                    })),
            );
        }
        Some(body.child(list))
    }

    fn retry_diff(cx: &Context<Self>) -> gpui::Stateful<Div> {
        button("diff-retry", "Retry").on_click(cx.listener(|shell, _, _, cx| {
            shell.watch_diff(cx);
            cx.notify();
        }))
    }
}

fn button(id: &'static str, label: &str) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .debug_selector(|| id.into())
        .keyboard_control()
        .cursor_pointer()
        .px(px(9.))
        .py(px(6.))
        .rounded(px(9.))
        .text_size(px(12.))
        .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
        .child(label.to_owned())
}

fn badge(file: &DiffFile) -> (&'static str, &'static str, gpui::Hsla) {
    let (letter, name, color) = if file.added.is_none() && file.unavailable.is_none() {
        ("B", "Binary", colors::TEXT_2)
    } else {
        match file.status {
            DiffStatus::Added => ("A", "New", colors::SUCCESS),
            DiffStatus::Deleted => ("D", "Deleted", colors::DANGER),
            DiffStatus::Renamed => ("R", "Renamed", colors::ACCENT_TEXT),
            DiffStatus::Modified => ("M", "Modified", colors::ACCENT_TEXT),
        }
    };
    (letter, name, color.to_hsla())
}
fn counts(file: &DiffFile) -> String {
    match (file.added, file.removed) {
        (Some(a), Some(r)) => format!("+{a} −{r}"),
        _ if file.unavailable.is_some() => "Unavailable".into(),
        _ => "bin".into(),
    }
}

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
                Ok(Ok(())) => shell.show_toast(format!("Opened {name} in editor"), false, cx),
                Ok(Err(e)) => shell.show_toast(e, true, cx),
                Err(e) => shell.show_toast(e.to_string(), true, cx),
            }));
        })
        .detach();
    }

    pub(super) fn render_diff(&self, cx: &mut Context<Self>) -> Div {
        let drawer = &self.workspace_shell.drawer;
        let body = div()
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .font_family(self.fonts.mono.clone())
            .text_size(px(12.));
        let (file, patch) = match &drawer.patch {
            Preview::Loading => return body.child("Loading…"),
            Preview::Unchanged => {
                return body.items_center().justify_center().child(
                    div()
                        .id("diff-unchanged")
                        .debug_selector(|| "diff-unchanged".into())
                        .child("This file has no changes."),
                );
            }
            Preview::Unavailable(reason) => {
                return body.items_center().justify_center().child(
                    div()
                        .id("diff-unavailable")
                        .debug_selector(|| "diff-unavailable".into())
                        .child(format!("Counts and patch unavailable. {reason}")),
                );
            }
            Preview::Failed(e) => {
                return body
                    .items_center()
                    .justify_center()
                    .child(e.clone())
                    .child(Self::retry_diff(cx));
            }
            Preview::Ready(file, patch) => (file, patch),
        };
        let Some(position) = drawer.key.as_ref().and_then(|k| drawer.positions.get(k)) else {
            return body;
        };
        let (_, name, color) = badge(&file.file);
        let relative = &file.file.path;
        let (directory, basename) = relative.split_at(relative.rfind('/').map_or(0, |i| i + 1));
        let mut header = div()
            .flex()
            .h(px(44.))
            .flex_shrink_0()
            .items_center()
            .gap(px(12.))
            .px(px(14.))
            .border_b_1()
            .border_color(colors::BORDER_FAINT.to_hsla())
            .child(
                div()
                    .rounded(px(6.))
                    .px(px(8.))
                    .text_color(color)
                    .bg(colors::BG_SELECTED.to_hsla())
                    .child(name),
            )
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .text_size(px(12.5))
                    .child(
                        div()
                            .id("diff-directory")
                            .debug_selector(|| "diff-directory".into())
                            .min_w_0()
                            .truncate()
                            .text_color(colors::TEXT_3.to_hsla())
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
            .child(counts(&file.file))
            .child(div().flex_1());
        if patch.hunks.len() > 1 {
            header = header.child(format!("{} hunks", patch.hunks.len()));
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
            Err(reason) => button("diff-editor-disabled", "Open in editor")
                .opacity(0.45)
                .tooltip(super::sync_tooltip(reason.into())),
            Ok(full) => {
                let name = relative.clone();
                let line = patch.first_change.max(1);
                button("diff-editor", "Open in editor").on_click(cx.listener(
                    move |shell, _, _, cx| {
                        shell.open_changed_file(
                            launcher.clone(),
                            full.clone(),
                            name.clone(),
                            line,
                            cx,
                        );
                    },
                ))
            }
        };
        header = header.child(editor.border_1().border_color(colors::BORDER.to_hsla()));
        let mut body = body.child(header);
        if let Some([old, new]) = file.sizes {
            return body.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .items_center()
                    .child("Binary file")
                    .child("There is no text diff to show.")
                    .child(format!("{old} → {new} bytes")),
            );
        }
        let top = position
            .scroll
            .0
            .borrow()
            .base_handle
            .logical_scroll_top()
            .0;
        if let Some((_, title)) = patch.hunks.iter().rev().find(|(index, _)| *index <= top) {
            body = body.child(separator(title).h(px(28.)));
        }
        let patch = patch.clone();
        let x = position.x;
        let selection = drawer.selection;
        let width = px(f32::from(u16::try_from(patch.width).unwrap_or(u16::MAX)) * 8.);
        let list = uniform_list(
            "patch",
            patch.lines.len(),
            cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|index| {
                        let line = &patch.lines[index];
                        let (sign, bg, fg) = match (line.old, line.new) {
                            (None, None) => return separator(&line.code).into_any_element(),
                            (Some(_), None) => ("−", 0x23_19_1a, 0xff_d5_d7),
                            (None, Some(_)) => ("+", 0x16_21_1d, 0xd3_f5_e5),
                            _ => ("", colors::BG_SURFACE.hex, 0xc9_c9_d0),
                        };
                        let selected =
                            selection.is_some_and(|(a, b)| (a.min(b)..=a.max(b)).contains(&index));
                        let number = |n: Option<u32>| {
                            div()
                                .w(px(44.))
                                .text_right()
                                .text_color(colors::TEXT_3.to_hsla())
                                .child(n.map_or_else(String::new, |v| v.to_string()))
                        };
                        div()
                            .id(("diff-line", index))
                            .debug_selector(|| format!("diff-line-{index}"))
                            .flex()
                            .w_full()
                            .h(px(20.))
                            .line_height(px(20.))
                            .whitespace_nowrap()
                            .bg(if selected {
                                colors::BG_SELECTED.to_hsla()
                            } else {
                                gpui::rgb(bg).into()
                            })
                            .text_color(gpui::rgb(fg))
                            .child(number(line.old))
                            .child(number(line.new))
                            .child(div().w(px(24.)).text_center().child(sign))
                            .child(
                                div()
                                    .flex_1()
                                    .overflow_hidden()
                                    .child(div().relative().left(-x).child(line.code.clone())),
                            )
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(move |shell, _, _, cx| {
                                    shell.workspace_shell.drawer.selection = Some((index, index));
                                    cx.notify();
                                }),
                            )
                            .on_mouse_move(cx.listener(
                                move |shell, event: &gpui::MouseMoveEvent, _, cx| {
                                    if event.dragging()
                                        && let Some((_, end)) =
                                            &mut shell.workspace_shell.drawer.selection
                                    {
                                        *end = index;
                                        cx.notify();
                                    }
                                },
                            ))
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&position.scroll)
        .size_full();
        body.child(
            div()
                .flex_1()
                .min_h_0()
                .on_scroll(cx.listener(move |shell, event: &gpui::ScrollEvent, _, cx| {
                    let drawer = &mut shell.workspace_shell.drawer;
                    if let Some(pos) = drawer
                        .key
                        .as_ref()
                        .and_then(|k| drawer.positions.get_mut(k))
                    {
                        let delta = event.delta.pixel_delta(px(20.));
                        let dx = if event.modifiers.shift && delta.x == px(0.) {
                            delta.y
                        } else {
                            delta.x
                        };
                        let viewport = pos.scroll.0.borrow().base_handle.bounds().size.width;
                        pos.x =
                            (pos.x - dx).clamp(px(0.), (width + px(112.) - viewport).max(px(0.)));
                        cx.notify();
                    }
                }))
                .child(list),
        )
    }

    pub(in crate::ui::shell) fn diff_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if self.state.route != crate::model::NavRoute::Workspace {
            return false;
        }
        let drawer = &self.workspace_shell.drawer;
        if key == "b" && drawer.workspace.is_some() {
            self.toggle_panel(cx);
            return true;
        }
        if key == "c"
            && let Some((a, b)) = drawer.selection
            && let Preview::Ready(_, patch) = &drawer.patch
        {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(patch.copy(a, b)));
            return true;
        }
        false
    }
}

fn separator(title: &str) -> Div {
    div()
        .h(px(20.))
        .w_full()
        .px(px(14.))
        .bg(colors::BG_CARD.to_hsla())
        .text_color(colors::ACCENT_TEXT.to_hsla())
        .truncate()
        .child(title.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unified_hunks_number_each_side_and_copy_code_only() {
        let patch = Patch::parse(
            "@@ -5,2 +5,2 @@ fn a\n ctx\n-old\n+new\n@@ -30 +30 @@\n-x\n+y\n",
            DiffStatus::Modified,
        );
        assert_eq!(patch.first_change, 6);
        assert_eq!(patch.hunks.len(), 2);
        assert_eq!(patch.copy(0, 5), "ctx\nold\nnew\nx\ny");
        assert_eq!(patch.lines[1].old, Some(6));
        assert_eq!(patch.lines[1].new, None);
        assert_eq!(patch.lines[2].old, None);
        assert_eq!(patch.lines[2].new, Some(6));
        assert_eq!(patch.lines[5].new, Some(30));
    }
}
