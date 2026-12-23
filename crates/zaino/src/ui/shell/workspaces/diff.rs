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
use crate::model::NavRoute;
use crate::model::effective::BAR_SEGMENTS;
use crate::motion::Tween;
use crate::theme::{colors, layout, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::components::{Button, button as shared_button};
use crate::ui::segmented::StackedBar;
use gpui::{
    Context, Div, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, UniformListScrollHandle, Window, div, px,
    uniform_list,
};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use zaino_protocol::{DiffFile, FileDiff, FileDiffParams, WorkspaceDiffParams};

const PANEL_OPEN_DURATION: Duration = Duration::from_millis(220);
const PANEL_PADDING: f32 = 14.0;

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

pub(super) struct Drawer {
    panel: Option<Panel>,
    open: bool,
    width: Option<Tween>,
    workspace: Option<String>,
    files: Option<Result<Vec<DiffFile>, String>>,
    refresh_task: Option<gpui::Task<()>>,
    key: Option<Key>,
    patch: Preview,
    positions: BTreeMap<Key, Position>,
    selection: Option<(usize, usize)>,
    category_bar: StackedBar<BAR_SEGMENTS>,
}

impl Default for Drawer {
    fn default() -> Self {
        Self {
            panel: None,
            open: false,
            width: None,
            workspace: None,
            files: None,
            refresh_task: None,
            key: None,
            patch: Preview::Loading,
            positions: BTreeMap::new(),
            selection: None,
            category_bar: StackedBar::new(false),
        }
    }
}

impl Drawer {
    fn prepare_width(&mut self, now: Instant, reduce_motion: bool) -> (f32, bool) {
        let target = if self.open {
            layout::RIGHT_PANEL_WIDTH
        } else {
            0.0
        };
        let tween = self
            .width
            .get_or_insert_with(|| Tween::settled(0.0, PANEL_OPEN_DURATION, reduce_motion));
        tween.set_reduce_motion(reduce_motion);
        tween.retarget_at(target, now);
        (tween.value_at(now), tween.active_at(now))
    }

    pub(super) fn prepare_category_bar(
        &mut self,
        targets: [f32; BAR_SEGMENTS],
        now: Instant,
        reduce_motion: bool,
    ) -> ([f32; BAR_SEGMENTS], bool) {
        self.category_bar.set_reduce_motion(reduce_motion);
        self.category_bar.retarget_at(targets, now);
        (
            self.category_bar.values_at(now),
            self.category_bar.active_at(now),
        )
    }
}

impl ZainoShell {
    fn panel_target_session(&self) -> Option<String> {
        let model = &self.workspace_shell.model;
        if let Some(Tab::Session(id) | Tab::Diff { session: id, .. }) = model.active() {
            return model.session(id).map(|_| id.clone());
        }
        let current = model.current()?;
        model
            .sessions_in(current)
            .max_by_key(|session| session.updated_at_ms)
            .map(|session| session.id.clone())
    }

    /// Opens the right panel on Effective config for the current Session.
    pub(in crate::ui::shell) fn open_effective_panel(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.panel_target_session() else {
            return;
        };
        let already_open = self.workspace_shell.drawer.open
            && self.workspace_shell.drawer.panel == Some(Panel::Effective);
        self.workspace_shell.drawer.panel = Some(Panel::Effective);
        self.workspace_shell.drawer.open = true;
        if !already_open {
            self.replay_session(&session_id, cx);
        }
        cx.notify();
    }

    pub(super) fn watch_diff(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let target_session = self.panel_target_session();
        let model = &self.workspace_shell.model;
        let drawer = &mut self.workspace_shell.drawer;
        let workspace = target_session
            .as_deref()
            .and_then(|id| model.session(id))
            .map(|s| s.workspace_id.clone());
        if drawer.workspace != workspace {
            drawer.files = None;
            drawer.workspace.clone_from(&workspace);
        }
        let active = model.active();
        let key = if self.state.route == NavRoute::Workspace {
            match (model.current(), active) {
                (Some(set), Some(Tab::Diff { session, path })) => {
                    Some((set.to_owned(), session.clone(), path.clone()))
                }
                _ => None,
            }
        } else {
            None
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
            drawer.open = false;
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
        let Some(session_id) = self.panel_target_session() else {
            return;
        };
        let opening = !self.workspace_shell.drawer.open;
        let diff_active = self.state.route == NavRoute::Workspace
            && matches!(self.workspace_shell.model.active(), Some(Tab::Diff { .. }));
        let drawer = &mut self.workspace_shell.drawer;
        drawer.open = opening;
        if opening {
            drawer.panel = Some(if diff_active {
                Panel::Diff
            } else {
                Panel::Effective
            });
        }
        let needs_replay = opening && drawer.panel == Some(Panel::Effective);
        if needs_replay {
            self.replay_session(&session_id, cx);
        }
        cx.notify();
    }

    pub(in crate::ui::shell) fn panel_button(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let enabled = self.panel_target_session().is_some();
        let mut control = shared_button("panel-toggle", Button::Quiet, enabled, window, cx)
            .debug_selector(|| "panel-toggle".into())
            .gap(unit(6.0))
            .child("Panel")
            .child(
                div()
                    .debug_selector(|| "panel-shortcut".into())
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(panel_shortcut()),
            );
        if enabled {
            control = control.on_click(cx.listener(|shell, _, _, cx| shell.toggle_panel(cx)));
        }
        control
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(in crate::ui::shell) fn show_diff_panel(&mut self, cx: &mut Context<Self>) {
        self.workspace_shell.drawer.panel = Some(Panel::Diff);
        self.workspace_shell.drawer.open = true;
        cx.notify();
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(in crate::ui::shell) fn screenshot_open_role_panel(&mut self, cx: &mut Context<Self>) {
        self.open_effective_panel(cx);
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(in crate::ui::shell) fn screenshot_close_panel(&mut self, cx: &mut Context<Self>) {
        self.workspace_shell.drawer.open = false;
        cx.notify();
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
        let partial = files.iter().any(|f| f.unavailable.is_some());
        let pill = crate::ui::components::context_chip("diff-pill")
            .debug_selector(|| "diff-pill".into())
            .flex_shrink_0()
            .font_family(self.fonts.mono.clone())
            .cursor_pointer()
            .keyboard_control()
            .on_click(cx.listener(|shell, _, _, cx| {
                shell.workspace_shell.drawer.panel = Some(Panel::Diff);
                shell.workspace_shell.drawer.open = true;
                cx.notify();
            }))
            .child(
                div()
                    .debug_selector(|| "diff-pill-added".into())
                    .text_color(colors::SUCCESS.to_hsla())
                    .child(format!("+{added}")),
            )
            .child(
                div()
                    .debug_selector(|| "diff-pill-removed".into())
                    .text_color(colors::DANGER.to_hsla())
                    .child(format!("−{removed}")),
            );
        Some(if partial {
            pill.child(
                div()
                    .text_color(colors::TEXT_3.to_hsla())
                    .child("(partial)"),
            )
        } else {
            pill
        })
    }

    pub(in crate::ui::shell) fn render_right_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        now: Instant,
    ) -> Div {
        let reduce_motion = cx.reduce_motion();
        let (width, width_active) = self
            .workspace_shell
            .drawer
            .prepare_width(now, reduce_motion);
        if width_active {
            window.request_animation_frame();
        }
        let open = self.workspace_shell.drawer.open;
        if width <= 0.0 && !open {
            return div();
        }
        let panel = self
            .workspace_shell
            .drawer
            .panel
            .unwrap_or(Panel::Effective);
        let session = self.panel_target_session();
        let body = match panel {
            Panel::Effective => {
                self.render_session_config_panel(session.as_deref(), window, cx, now)
            }
            Panel::Diff => self.render_diff_panel(session.as_deref(), cx),
        };
        let title = match panel {
            Panel::Effective => "Effective config",
            Panel::Diff => "Diff",
        };
        let mut host = div()
            .debug_selector(|| "right-panel-host".into())
            .w(unit(width))
            .h_full()
            .flex_shrink_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .pt(unit(layout::MAIN_PANEL_MARGIN))
            .pb(unit(layout::MAIN_PANEL_MARGIN));
        if width > 0.0 {
            host = host.child(
                div()
                    .debug_selector(|| "right-panel".into())
                    .w(unit(layout::RIGHT_PANEL_INNER_WIDTH))
                    .flex_shrink_0()
                    .flex_1()
                    .min_h(unit(0.0))
                    .flex()
                    .flex_col()
                    .rounded(unit(layout::PANEL_RADIUS))
                    .border_1()
                    .border_color(colors::BORDER_FAINT.to_hsla())
                    .bg(colors::BG_SURFACE.to_hsla())
                    .p(unit(PANEL_PADDING))
                    .overflow_hidden()
                    .child(
                        div()
                            .debug_selector(|| "panel-title".into())
                            .flex_shrink_0()
                            .text_size(unit(13.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(colors::TEXT.to_hsla())
                            .child(title),
                    )
                    .child(body),
            );
        }
        host
    }

    fn render_diff_panel(&self, session_id: Option<&str>, cx: &mut Context<Self>) -> Div {
        let drawer = &self.workspace_shell.drawer;
        let mut body = div()
            .debug_selector(|| "diff-panel".into())
            .mt(unit(2.0))
            .flex()
            .flex_col()
            .flex_1()
            .min_h(unit(0.0));
        let files = match &drawer.files {
            None => return body.child(panel_message("Loading…".into())),
            Some(Err(e)) => {
                return body
                    .child(panel_message(e.clone()))
                    .child(Self::retry_diff(cx));
            }
            Some(Ok(files)) => files,
        };
        if files.is_empty() {
            return body.child(
                div()
                    .debug_selector(|| "diff-file-count-0".into())
                    .text_size(unit(12.0))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child("No changes yet"),
            );
        }
        body = body.child(
            div()
                .debug_selector(|| format!("diff-file-count-{}", files.len()))
                .mb(unit(8.0))
                .text_size(unit(12.0))
                .text_color(colors::TEXT_3.to_hsla())
                .child(format!(
                    "{} {} changed",
                    files.len(),
                    if files.len() == 1 { "file" } else { "files" }
                )),
        );
        let Some(session) = session_id else {
            return body;
        };
        let mut list = div()
            .id("diff-files")
            .flex_1()
            .min_h(unit(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col();
        for (i, file) in files.iter().enumerate() {
            let tab = Tab::Diff {
                session: session.to_owned(),
                path: file.path.clone(),
            };
            let selected = self.state.route == NavRoute::Workspace
                && self.workspace_shell.model.active() == Some(&tab);
            let (dir, name) = file
                .path
                .rsplit_once('/')
                .map_or(("", file.path.as_str()), |(dir, name)| (dir, name));
            let dir_label = if dir.is_empty() {
                String::new()
            } else {
                format!("{dir}/")
            };
            let (letter, _, color) = badge(file);
            list = list.child(
                div()
                    .id(("diff-file", i))
                    .debug_selector(|| format!("diff-file-{i}"))
                    .keyboard_control()
                    .flex()
                    .items_center()
                    .w_full()
                    .h(unit(40.0))
                    .gap(unit(9.0))
                    .px(unit(8.0))
                    .rounded(unit(9.0))
                    .cursor_pointer()
                    .font_family(self.fonts.mono.clone())
                    .text_size(unit(11.0))
                    .bg(if selected {
                        colors::BG_SELECTED
                    } else {
                        colors::TRANSPARENT
                    }
                    .to_hsla())
                    .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                    .child(
                        div()
                            .debug_selector(|| format!("diff-file-letter-{i}"))
                            .w(unit(12.0))
                            .flex_shrink_0()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_size(unit(11.0))
                            .text_color(color)
                            .child(letter),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(unit(0.0))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(unit(11.5))
                                    .line_height(unit(16.0))
                                    .text_color(colors::TEXT.to_hsla())
                                    .child(name.to_owned()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(unit(10.0))
                                    .line_height(unit(13.0))
                                    .text_color(colors::TEXT_MUTED.to_hsla())
                                    .child(dir_label),
                            ),
                    )
                    .child(panel_counts(file, i))
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.change_workspace_tabs(cx, |model| model.open(tab.clone()));
                    })),
            );
        }
        body.child(crate::ui::scrollbar::scrolled("diff-files", list))
    }

    fn retry_diff(cx: &Context<Self>) -> gpui::Stateful<Div> {
        button("diff-retry", "Retry").on_click(cx.listener(|shell, _, _, cx| {
            shell.watch_diff(cx);
            cx.notify();
        }))
    }
}

fn panel_shortcut() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘B"
    } else {
        "Ctrl+B"
    }
}

fn panel_message(message: String) -> Div {
    div()
        .text_size(unit(12.0))
        .text_color(colors::TEXT_3.to_hsla())
        .child(message)
}

fn panel_counts(file: &DiffFile, index: usize) -> Div {
    let mut counts = div()
        .debug_selector(move || format!("diff-counts-{index}"))
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(unit(3.0))
        .text_size(unit(11.0));
    match (file.added, file.removed) {
        (Some(added), Some(removed)) if added > 0 || removed > 0 => {
            if added > 0 {
                counts = counts.child(
                    div()
                        .text_color(colors::SUCCESS.to_hsla())
                        .child(format!("+{added}")),
                );
            }
            if removed > 0 {
                counts = counts.child(
                    div()
                        .text_color(colors::DANGER.to_hsla())
                        .child(format!("−{removed}")),
                );
            }
        }
        (Some(_), Some(_)) if file.unavailable.is_none() => {
            counts = counts.child(div().text_color(colors::TEXT_3.to_hsla()).child("0"));
        }
        _ if file.unavailable.is_some() => {
            counts = counts.child(
                div()
                    .text_color(colors::TEXT_3.to_hsla())
                    .child("Unavailable"),
            );
        }
        _ => {
            counts = counts.child(div().text_color(colors::TEXT_2.to_hsla()).child("bin"));
        }
    }
    counts
}

fn button(id: &'static str, label: &str) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .debug_selector(|| id.into())
        .keyboard_control()
        .cursor_pointer()
        .px(unit(9.))
        .py(unit(6.))
        .rounded(unit(9.))
        .text_size(unit(12.))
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
            .debug_selector(|| "diff-header".into())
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
                .child(crate::ui::scrollbar::scrollbars_for(
                    "patch",
                    crate::ui::scrollbar::ScrollSource::Shifted {
                        handle: position.scroll.0.borrow().base_handle.clone(),
                        content_width: width + px(112.),
                        x,
                    },
                    list,
                )),
        )
    }

    pub(in crate::ui::shell) fn diff_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if key == "b" && self.panel_target_session().is_some() {
            self.toggle_panel(cx);
            return true;
        }
        if self.state.route != NavRoute::Workspace {
            return false;
        }
        let drawer = &self.workspace_shell.drawer;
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
    fn drawer_width_tweens_220ms_interrupts_and_reduce_motion_jumps() {
        let t0 = Instant::now();
        let mut drawer = Drawer {
            open: true,
            ..Drawer::default()
        };
        let (start, active) = drawer.prepare_width(t0, false);
        assert_eq!(start, 0.0);
        assert!(active);

        let middle_time = t0 + Duration::from_millis(110);
        let (middle, active) = drawer.prepare_width(middle_time, false);
        assert!(active);
        assert!(middle > 0.0 && middle < 272.0);

        drawer.open = false;
        let (reversed, active) = drawer.prepare_width(middle_time, false);
        assert!(active);
        assert!(
            (reversed - middle).abs() < 1e-3,
            "closing starts from the current width"
        );
        let settled = drawer.prepare_width(middle_time + PANEL_OPEN_DURATION, false);
        assert!(!settled.1);
        assert!(settled.0.abs() < 1e-3);

        let mut reduced = Drawer {
            open: true,
            ..Drawer::default()
        };
        let (open, active) = reduced.prepare_width(t0, true);
        assert_eq!(open, 272.0);
        assert!(!active);
        reduced.open = false;
        let (closed, active) = reduced.prepare_width(t0 + Duration::from_millis(50), true);
        assert_eq!(closed, 0.0);
        assert!(!active);

        let mut interrupted = Drawer {
            open: true,
            ..Drawer::default()
        };
        assert!(interrupted.prepare_width(t0, false).1);
        let (jumped, active) = interrupted.prepare_width(t0 + Duration::from_millis(50), true);
        assert_eq!(jumped, 272.0);
        assert!(!active);
    }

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
