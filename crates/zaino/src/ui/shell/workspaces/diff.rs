use zaino_protocol::DiffStatus;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineKind {
    Context,
    Added,
    Removed,
}

struct Line {
    old: Option<u32>,
    new: Option<u32>,
    kind: LineKind,
    code: String,
    number: usize,
}

struct Hunk {
    number: usize,
    range: String,
    symbol: String,
    skipped: Option<String>,
}

enum Row {
    Line(Line),
    Separator(Hunk),
}

#[derive(Default)]
struct Patch {
    rows: Vec<Row>,
    hunk_count: usize,
    first_change: u32,
    width: usize,
    line_count: usize,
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
                let hunk_no = patch.hunk_count;
                patch.hunk_count += 1;
                if !matches!(status, DiffStatus::Added | DiffStatus::Deleted) {
                    let end = row[2..]
                        .find("@@")
                        .map_or(row.len(), |offset| (offset + 4).min(row.len()));
                    let range = row[..end].to_owned();
                    let symbol = row[end..].trim().to_owned();
                    let skipped = (skipped > 0).then(|| format!("{skipped} unchanged lines above"));
                    patch.rows.push(Row::Separator(Hunk {
                        number: hunk_no,
                        range,
                        symbol,
                        skipped,
                    }));
                }
                continue;
            }
            if !started {
                continue;
            }
            let Some(sign @ (b'+' | b'-' | b' ')) = row.as_bytes().first().copied() else {
                continue;
            };
            let kind = match sign {
                b'+' => LineKind::Added,
                b'-' => LineKind::Removed,
                _ => LineKind::Context,
            };
            if kind != LineKind::Context && patch.first_change == 0 {
                patch.first_change = new.max(1);
            }
            let code = row[1..].to_owned();
            patch.width = patch.width.max(code.chars().count());
            let line_no = patch.line_count;
            patch.line_count += 1;
            patch.rows.push(Row::Line(Line {
                old: (sign != b'+').then_some(old),
                new: (sign != b'-').then_some(new),
                kind,
                code,
                number: line_no,
            }));
            old = old.saturating_add(u32::from(sign != b'+'));
            new = new.saturating_add(u32::from(sign != b'-'));
        }
        patch
    }

    fn copy(&self, a: usize, b: usize) -> String {
        self.rows[a.min(b)..=a.max(b)]
            .iter()
            .filter_map(|row| match row {
                Row::Line(line) => Some(line.code.as_str()),
                Row::Separator(_) => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "file sizes and line widths fit in f32"
)]
fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let value = bytes as f64;
    let (scaled, unit) = if value < KB {
        (value, "B")
    } else if value < MB {
        (value / KB, "KB")
    } else if value < GB {
        (value / MB, "MB")
    } else {
        (value / GB, "GB")
    };
    if unit == "B" || (scaled - scaled.round()).abs() < 0.05 {
        format!("{scaled:.0} {unit}")
    } else {
        format!("{scaled:.1} {unit}")
    }
}

use super::{Tab, ZainoShell};
use crate::assets::{FontFamilies, IconName};
use crate::model::NavRoute;
use crate::model::effective::{
    BAR_SEGMENTS, bar_category, category_color, category_totals, source_kind, token_label,
};
use crate::motion::Tween;
use crate::theme::{ColorToken, colors, layout, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::components::{Button, button as shared_button, icon};
use crate::ui::segmented::{StackedBar, segment_fractions};
use crate::ui::views::effective_config::{EffectiveConfigView, render_source_pill};
use gpui::{
    Context, Div, Entity, InteractiveElement as _, IntoElement as _, ListAlignment, ListState,
    ParentElement as _, Pixels, Render, Stateful, StatefulInteractiveElement as _, Styled as _,
    Subscription, WeakEntity, Window, div, list, px,
};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use zaino_protocol::{
    DiffFile, EffectiveConfigRowDto, FileDiff, FileDiffParams, LoadTimingKind, WorkspaceDiffParams,
};

const PANEL_OPEN_DURATION: Duration = Duration::from_millis(220);
const PANEL_PADDING: f32 = 14.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Panel {
    Effective,
    Diff,
}

struct Position {
    scroll: RefCell<ListState>,
    x: Pixels,
    patch: RefCell<Option<Arc<Patch>>>,
    rem: Cell<f32>,
}

impl Default for Position {
    fn default() -> Self {
        Self {
            scroll: RefCell::new(ListState::new(0, ListAlignment::Top, px(180.0))), // fixed-px: virtual list prefetch distance
            x: px(0.0),
            patch: RefCell::new(None),
            rem: Cell::new(16.0),
        }
    }
}

impl Position {
    fn sync(&self, patch: &Arc<Patch>, rem: f32) {
        let changed = self
            .patch
            .borrow()
            .as_ref()
            .is_none_or(|old| !Arc::ptr_eq(old, patch));
        let rem_changed = (self.rem.get() - rem).abs() > f32::EPSILON;
        if !changed && !rem_changed {
            return;
        }
        let old = self.scroll.borrow().item_count();
        let new = patch.rows.len();
        if old == 0 && new > 0 {
            // Small diffs can measure every row once so scrolling and sticky lookup are exact.
            // Large diffs keep lazy measurement and a wider overdraw to stay virtualised.
            let list = ListState::new(new, ListAlignment::Top, px(600.0)); // fixed-px: virtual list prefetch distance
            *self.scroll.borrow_mut() = if new <= 400 { list.measure_all() } else { list };
        } else {
            let scroll = self.scroll.borrow();
            if old > new {
                scroll.splice(new..old, 0);
            } else if old < new {
                scroll.splice(old..old, new - old);
            }
            if new > 0 {
                scroll.remeasure_items(0..new);
            }
        }
        *self.patch.borrow_mut() = Some(patch.clone());
        self.rem.set(rem);
    }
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

impl Preview {
    /// Both previews without a patch show the same text.
    fn same_text(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Unchanged, Self::Unchanged) => true,
            (Self::Failed(a), Self::Failed(b)) | (Self::Unavailable(a), Self::Unavailable(b)) => {
                a == b
            }
            _ => false,
        }
    }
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
    revision: u64,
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
            revision: 0,
        }
    }
}

impl Drawer {
    fn touch(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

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
        self.workspace_shell.drawer.touch();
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
            drawer.touch();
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
            drawer.touch();
        }
        let Some(workspace_id) = workspace else {
            drawer.panel = None;
            drawer.open = false;
            drawer.touch();
            return;
        };
        // One refresh owns both calls. Keep the current preview visible while it runs.
        if self.state.route != NavRoute::Workspace || drawer.refresh_task.is_some() {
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
                // The list request of an older Daemon reads the diff every two seconds.
                // An equal result draws the same picture.
                if drawer.files.as_ref() == Some(&files)
                    && (same || drawer.patch.same_text(&preview))
                {
                    return;
                }
                if !same {
                    drawer.selection = None;
                }
                drawer.files = Some(files);
                drawer.patch = preview;
                drawer.touch();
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
        drawer.touch();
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
        self.workspace_shell.drawer.touch();
        cx.notify();
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(in crate::ui::shell) fn screenshot_open_role_panel(&mut self, cx: &mut Context<Self>) {
        self.open_effective_panel(cx);
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(in crate::ui::shell) fn screenshot_close_panel(&mut self, cx: &mut Context<Self>) {
        self.workspace_shell.drawer.open = false;
        self.workspace_shell.drawer.touch();
        cx.notify();
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(in crate::ui::shell) fn screenshot_scroll_diff(
        &mut self,
        columns: f32,
        lines: f32,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.workspace_shell.drawer.key.clone() else {
            return;
        };
        if let Some(position) = self.workspace_shell.drawer.positions.get_mut(&key) {
            if lines != 0.0 {
                position.scroll.borrow().scroll_by(px(lines));
            }
            if columns != 0.0 {
                position.x = px(columns);
            }
        }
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
                shell.workspace_shell.drawer.touch();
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
            crate::ui::next_motion_frame(window);
        }
        let open = self.workspace_shell.drawer.open;
        if width <= 0.0 && !open {
            return div();
        }
        div()
            .debug_selector(|| "right-panel-host".into())
            .w(unit(width))
            .h_full()
            .flex_shrink_0()
            .overflow_hidden()
            .child(
                self.right_panel
                    .clone()
                    .cached(gpui::StyleRefinement::default().size_full()),
            )
    }
}

#[derive(Clone, PartialEq, Eq)]
struct RightPanelKey {
    panel: Panel,
    drawer_revision: u64,
    target_session: Option<String>,
    active_diff: Option<(String, String)>,
    effective: Option<EffectiveKey>,
}

type EffectiveKey = (bool, Option<(u64, u64)>, u64);

fn right_panel_key(shell: &ZainoShell) -> RightPanelKey {
    let panel = shell
        .workspace_shell
        .drawer
        .panel
        .unwrap_or(Panel::Effective);
    let target = shell.panel_target_session();
    let active_diff = if shell.state.route == NavRoute::Workspace {
        match shell.workspace_shell.model.active() {
            Some(Tab::Diff { session, path }) => Some((session.clone(), path.clone())),
            _ => None,
        }
    } else {
        None
    };
    match panel {
        Panel::Effective => {
            let timeline = target
                .as_deref()
                .and_then(|id| shell.workspace_shell.sessions.timelines.get(id));
            let effective = target.as_ref().map(|_| {
                (
                    timeline.is_some_and(|timeline| timeline.subscribed),
                    timeline
                        .and_then(|timeline| timeline.usage.map(|usage| (usage.used, usage.size))),
                    timeline.map_or(0, |timeline| timeline.config_revision),
                )
            });
            RightPanelKey {
                panel,
                drawer_revision: 0,
                target_session: target,
                active_diff: None,
                effective,
            }
        }
        Panel::Diff => RightPanelKey {
            panel,
            drawer_revision: shell.workspace_shell.drawer.revision,
            target_session: target,
            active_diff,
            effective: None,
        },
    }
}

fn right_panel_snapshot(shell: &ZainoShell, key: &RightPanelKey) -> RightPanelSnapshot {
    match key.panel {
        Panel::Effective => {
            let session_id = key.target_session.clone();
            let timeline = session_id
                .as_deref()
                .and_then(|id| shell.workspace_shell.sessions.timelines.get(id))
                .filter(|timeline| timeline.subscribed);
            let snapshot = EffectivePanelSnapshot {
                session_id,
                loading: key.target_session.is_some() && timeline.is_none(),
                context: timeline
                    .and_then(|timeline| timeline.usage.map(|usage| (usage.used, usage.size))),
                config: timeline.and_then(|timeline| timeline.config.clone()),
            };
            RightPanelSnapshot {
                body: RightPanelBody::Effective(snapshot),
            }
        }
        Panel::Diff => RightPanelSnapshot {
            body: RightPanelBody::Diff(DiffPanelSnapshot {
                files: shell.workspace_shell.drawer.files.clone(),
                session_id: key.target_session.clone(),
                active_diff: key.active_diff.clone(),
            }),
        },
    }
}

#[derive(Clone)]
struct EffectivePanelSnapshot {
    session_id: Option<String>,
    loading: bool,
    context: Option<(u64, u64)>,
    config: Option<zaino_protocol::SessionEffectiveConfig>,
}

#[derive(Clone)]
struct DiffPanelSnapshot {
    files: Option<Result<Vec<DiffFile>, String>>,
    session_id: Option<String>,
    active_diff: Option<(String, String)>,
}

#[derive(Clone)]
enum RightPanelBody {
    Effective(EffectivePanelSnapshot),
    Diff(DiffPanelSnapshot),
}

#[derive(Clone)]
struct RightPanelSnapshot {
    body: RightPanelBody,
}

pub(crate) struct RightPanel {
    shell: WeakEntity<ZainoShell>,
    fonts: FontFamilies,
    key: Option<RightPanelKey>,
    snapshot: Option<RightPanelSnapshot>,
    category_bar: StackedBar<BAR_SEGMENTS>,
    _shell_subscription: Subscription,
}

impl RightPanel {
    pub(in crate::ui::shell) fn new(
        shell: &Entity<ZainoShell>,
        fonts: FontFamilies,
        cx: &mut Context<Self>,
    ) -> Self {
        let weak = shell.downgrade();
        let subscription = cx.observe(shell, |view, shell, cx| {
            let key = {
                let shell = shell.read(cx);
                right_panel_key(shell)
            };
            if view.key.as_ref() != Some(&key) {
                let snapshot = {
                    let shell = shell.read(cx);
                    right_panel_snapshot(shell, &key)
                };
                view.key = Some(key);
                view.snapshot = Some(snapshot);
                cx.notify();
            }
        });
        Self {
            shell: weak,
            fonts,
            key: None,
            snapshot: None,
            category_bar: StackedBar::new(false),
            _shell_subscription: subscription,
        }
    }
}

impl Render for RightPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::RightPanel);
        if self.snapshot.is_none()
            && let Some(shell) = self.shell.upgrade()
        {
            let key = {
                let shell = shell.read(cx);
                right_panel_key(shell)
            };
            let snapshot = {
                let shell = shell.read(cx);
                right_panel_snapshot(shell, &key)
            };
            self.key = Some(key);
            self.snapshot = Some(snapshot);
        }
        let Some(snapshot) = self.snapshot.clone() else {
            return div();
        };
        let now = cx.background_executor().now();
        let (title, body) = match snapshot.body {
            RightPanelBody::Effective(data) => (
                "Effective config",
                self.render_effective_panel(&data, window, cx, now),
            ),
            RightPanelBody::Diff(data) => ("Diff", self.render_diff_panel(&data, window, cx)),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .pt(unit(layout::MAIN_PANEL_MARGIN))
            .pb(unit(layout::MAIN_PANEL_MARGIN))
            .child(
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
            )
    }
}

impl RightPanel {
    fn render_effective_panel(
        &mut self,
        data: &EffectivePanelSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
        now: Instant,
    ) -> Div {
        let panel = div()
            .debug_selector(|| "effective-panel".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_h(unit(0.0))
            .text_size(unit(12.0));
        let Some(session_id) = data.session_id.as_deref() else {
            return panel.child("Open a Session to see its config.");
        };
        if data.loading {
            return panel.child("Loading…");
        }
        let mut panel = panel;
        if let Some((used, size)) = data.context {
            panel = panel.child(
                div()
                    .debug_selector(|| format!("session-context-{used}-{size}"))
                    .mb(unit(6.0))
                    .font_family(self.fonts.mono.clone())
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(format!("Context {used} / {size} tok")),
            );
        }
        let Some(config) = &data.config else {
            return panel.child("No config recorded for this Session.");
        };
        let estimate = config.total_at_start_tokens;
        let totals = category_totals(
            config
                .rows
                .iter()
                .filter(|row| row.timing == LoadTimingKind::AtStart),
        );
        let targets = segment_fractions(totals.map(|total| total.tokens));
        self.category_bar.set_reduce_motion(cx.reduce_motion());
        self.category_bar.retarget_at(targets, now);
        let values = self.category_bar.values_at(now);
        if self.category_bar.active_at(now) && window.is_visible() {
            crate::ui::next_motion_frame(window);
        }
        let bar = EffectiveConfigView::render_category_bar(&totals, &values);
        let mut list = div()
            .id(gpui::SharedString::from(format!(
                "session-config-{session_id}"
            )))
            .flex_1()
            .min_h(unit(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col();
        let mut timing = None;
        for row in &config.rows {
            if timing != Some(row.timing) {
                timing = Some(row.timing);
                list = list.child(
                    div()
                        .py(unit(4.0))
                        .text_size(unit(10.5))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(match row.timing {
                            LoadTimingKind::AtStart => "AT START",
                            LoadTimingKind::OnDemand => "ON DEMAND",
                        }),
                );
            }
            list = list.child(self.session_config_row(row));
        }
        panel
            .child(
                crate::theme::typography(crate::theme::TextRole::BigNumber)
                    .debug_selector(|| format!("session-estimate-{estimate}"))
                    .mt(unit(8.0))
                    .text_size(unit(34.0))
                    .text_color(colors::TEXT.to_hsla())
                    .child(format!("≈{}", format_tokens(estimate))),
            )
            .child(
                div()
                    .text_size(unit(12.0))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child("tokens packed"),
            )
            .child(div().mt(unit(10.0)).mb(unit(14.0)).child(bar))
            .child(crate::ui::scrollbar::scrolled(
                format!("session-config-{session_id}"),
                list,
            ))
    }

    fn session_config_row(&self, row: &EffectiveConfigRowDto) -> Div {
        let color = category_color(bar_category(row.category)).to_hsla();
        div()
            .debug_selector(|| format!("session-config-{}", row.name))
            .flex()
            .items_center()
            .h(unit(40.0))
            .px(unit(6.0))
            .gap(unit(9.0))
            .child(
                div()
                    .w(unit(3.0))
                    .h(unit(20.0))
                    .flex_shrink_0()
                    .rounded(unit(3.0))
                    .bg(color),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(unit(0.0))
                    .font_family(self.fonts.mono.clone())
                    .text_size(unit(11.5))
                    .truncate()
                    .text_color(colors::TEXT_BODY.to_hsla())
                    .child(row.name.clone()),
            )
            .child(render_source_pill(&source_kind(row)))
            .child(
                div()
                    .debug_selector(|| format!("session-config-token-{}", row.name))
                    .flex_shrink_0()
                    .font_family(self.fonts.mono.clone())
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child(token_label(row)),
            )
    }

    fn render_diff_panel(
        &self,
        data: &DiffPanelSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut body = div()
            .debug_selector(|| "diff-panel".into())
            .mt(unit(2.0))
            .flex()
            .flex_col()
            .flex_1()
            .min_h(unit(0.0));
        let files = match &data.files {
            None => return body.child(panel_message("Loading…".into())),
            Some(Err(e)) => {
                return body.child(panel_message(e.clone())).child(self.retry_diff(
                    "diff-panel-retry",
                    window,
                    cx,
                ));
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
        let Some(session) = data.session_id.as_deref() else {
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
            let selected =
                data.active_diff
                    .as_ref()
                    .is_some_and(|(selected_session, selected_path)| {
                        selected_session == session && selected_path == &file.path
                    });
            let (dir, name) = file
                .path
                .rsplit_once('/')
                .map_or(("", file.path.as_str()), |(dir, name)| (dir, name));
            let dir_label = if dir.is_empty() {
                String::new()
            } else {
                format!("{dir}/")
            };
            let badge = badge(file);
            let shell = self.shell.clone();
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
                            .text_color(badge.fg.to_hsla())
                            .child(badge.letter),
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
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if let Some(shell) = shell.upgrade() {
                            shell.update(cx, |shell, cx| {
                                shell.change_workspace_tabs(cx, |model| model.open(tab.clone()));
                            });
                        }
                    })),
            );
        }
        body.child(crate::ui::scrollbar::scrolled("diff-files", list))
    }

    fn retry_diff(
        &self,
        id: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let shell = self.shell.clone();
        shared_button(id, Button::Bordered, true, window, cx)
            .debug_selector(move || id.into())
            .h(unit(28.0))
            .px(unit(11.0))
            .child("Retry")
            .on_click(cx.listener(move |_, _, _, cx| {
                if let Some(shell) = shell.upgrade() {
                    shell.update(cx, |shell, cx| {
                        shell.watch_diff(cx);
                        cx.notify();
                    });
                }
            }))
    }
}

fn format_tokens(tokens: usize) -> String {
    let digits = tokens.to_string();
    let mut formatted = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, character) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            formatted.push(',');
        }
        formatted.push(character);
    }
    formatted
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

struct Badge {
    letter: &'static str,
    name: &'static str,
    fg: ColorToken,
    bg: ColorToken,
}

fn badge(file: &DiffFile) -> Badge {
    if file.added.is_none() && file.removed.is_none() && file.unavailable.is_none() {
        Badge {
            letter: "B",
            name: "Binary",
            fg: colors::TEXT_2,
            bg: colors::DIFF_BADGE_BINARY_BG,
        }
    } else {
        match file.status {
            DiffStatus::Added => Badge {
                letter: "A",
                name: "New",
                fg: colors::SUCCESS,
                bg: colors::DIFF_BADGE_ADDED_BG,
            },
            DiffStatus::Deleted => Badge {
                letter: "D",
                name: "Deleted",
                fg: colors::DANGER,
                bg: colors::DIFF_BADGE_DELETED_BG,
            },
            DiffStatus::Renamed => Badge {
                letter: "R",
                name: "Renamed",
                fg: colors::ACCENT_TEXT,
                bg: colors::DIFF_BADGE_MODIFIED_BG,
            },
            DiffStatus::Modified => Badge {
                letter: "M",
                name: "Modified",
                fg: colors::ACCENT_TEXT,
                bg: colors::DIFF_BADGE_MODIFIED_BG,
            },
        }
    }
}

fn header_counts(file: &DiffFile) -> Div {
    let mut counts = div()
        .debug_selector(|| "diff-header-counts".into())
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(unit(6.0))
        .text_size(unit(12.0));
    let added = file.added.unwrap_or(0);
    let removed = file.removed.unwrap_or(0);
    if added > 0 {
        counts = counts.child(
            div()
                .debug_selector(|| "diff-header-added".into())
                .text_color(colors::SUCCESS.to_hsla())
                .child(format!("+{added}")),
        );
    }
    if removed > 0 {
        counts = counts.child(
            div()
                .debug_selector(|| "diff-header-removed".into())
                .text_color(colors::DANGER.to_hsla())
                .child(format!("−{removed}")),
        );
    }
    if added == 0 && removed == 0 && file.unavailable.is_some() {
        counts = counts.child(
            div()
                .text_color(colors::TEXT_3.to_hsla())
                .child("Unavailable"),
        );
    }
    counts
}

fn centered_column() -> Div {
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(unit(10.0))
}

fn icon_tile(selector: &'static str) -> Div {
    div()
        .debug_selector(move || selector.into())
        .size(unit(44.0))
        .rounded(unit(12.0))
        .bg(colors::BG_HOVER.to_hsla())
        .flex()
        .items_center()
        .justify_center()
        .child(icon(IconName::File, colors::TEXT_2).size(unit(20.0)))
}

fn separator_view(hunk: &Hunk, sticky: bool) -> Div {
    let base = if sticky {
        format!("diff-sticky-separator-{}", hunk.number)
    } else {
        format!("diff-separator-{}", hunk.number)
    };
    let range_selector = format!("{base}-range");
    let symbol_selector = format!("{base}-symbol");
    let skipped_selector = format!("{base}-skipped");
    let mut row = div()
        .debug_selector(move || base.clone())
        .h(unit(28.0))
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .gap(unit(14.0))
        .px(unit(14.0))
        .bg(colors::BG_CARD.to_hsla())
        .border_t_1()
        .border_b_1()
        .border_color(colors::BORDER_FAINT.to_hsla())
        .line_height(unit(26.0))
        .overflow_hidden()
        .child(
            div()
                .debug_selector(move || range_selector.clone())
                .flex_shrink_0()
                .text_color(colors::ACCENT_TEXT.to_hsla())
                .child(hunk.range.clone()),
        );
    if !hunk.symbol.is_empty() {
        row = row.child(
            div()
                .debug_selector(move || symbol_selector.clone())
                .min_w(unit(0.0))
                .truncate()
                .text_color(colors::TEXT_3.to_hsla())
                .child(hunk.symbol.clone()),
        );
    }
    if let Some(skipped) = &hunk.skipped {
        row = row.child(
            div()
                .debug_selector(move || skipped_selector.clone())
                .flex_shrink_0()
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(skipped.clone()),
        );
    }
    row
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

    pub(super) fn render_diff(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let drawer = &self.workspace_shell.drawer;
        let body = div()
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .font_family(self.fonts.mono.clone())
            .text_size(unit(12.0));
        let rem = window.rem_size();
        let (file, patch) = match &drawer.patch {
            Preview::Loading => {
                return body
                    .items_center()
                    .justify_center()
                    .font_family(self.fonts.ui.clone())
                    .text_size(unit(13.0))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child("Loading…");
            }
            Preview::Unchanged => {
                return body.items_center().justify_center().child(
                    div()
                        .id("diff-unchanged")
                        .debug_selector(|| "diff-unchanged".into())
                        .font_family(self.fonts.ui.clone())
                        .text_size(unit(13.0))
                        .text_color(colors::TEXT_3.to_hsla())
                        .child("This file has no changes."),
                );
            }
            Preview::Unavailable(reason) => {
                return body.items_center().justify_center().child(
                    div()
                        .id("diff-unavailable")
                        .debug_selector(|| "diff-unavailable".into())
                        .font_family(self.fonts.ui.clone())
                        .text_size(unit(13.0))
                        .text_color(colors::TEXT_3.to_hsla())
                        .child(format!("Counts and patch unavailable. {reason}")),
                );
            }
            Preview::Failed(reason) => {
                return body.child(
                    centered_column()
                        .child(icon_tile("diff-failed-icon"))
                        .child(
                            div()
                                .debug_selector(|| "diff-failed".into())
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(unit(14.0))
                                .font_family(self.fonts.ui.clone())
                                .text_size(unit(13.0))
                                .child(
                                    div()
                                        .debug_selector(|| "diff-failed-reason".into())
                                        .max_w(unit(440.0))
                                        .text_center()
                                        .text_color(colors::TEXT_3.to_hsla())
                                        .child(reason.clone()),
                                )
                                .child(Self::retry_diff_in_tab("diff-retry", window, cx)),
                        ),
                );
            }
            Preview::Ready(file, patch) => (file, patch),
        };
        let Some(position) = drawer.key.as_ref().and_then(|k| drawer.positions.get(k)) else {
            return body;
        };
        position.sync(patch, f32::from(rem));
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
                    .tooltip(super::sync_tooltip(reason.into()))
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
        header = header.child(editor);
        let body = body.child(header);
        if let Some([old, new]) = file.sizes {
            let size = format!("{} → {}", format_size(old), format_size(new));
            return body.child(
                centered_column()
                    .child(icon_tile("diff-binary-icon"))
                    .child(
                        div()
                            .debug_selector(|| "diff-binary".into())
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(unit(10.0))
                            .child(
                                div()
                                    .debug_selector(|| "diff-binary-title".into())
                                    .font_family(self.fonts.ui.clone())
                                    .text_size(unit(13.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(colors::TEXT.to_hsla())
                                    .child("Binary file"),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "diff-binary-subtitle".into())
                                    .font_family(self.fonts.ui.clone())
                                    .text_size(unit(13.0))
                                    .text_color(colors::TEXT_3.to_hsla())
                                    .child("There is no text diff to show."),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "diff-binary-size".into())
                                    .font_family(self.fonts.mono.clone())
                                    .text_size(unit(12.0))
                                    .text_color(colors::TEXT_2.to_hsla())
                                    .child(size),
                            ),
                    ),
            );
        }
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
                    let selected =
                        selection.is_some_and(|(a, b)| (a.min(b)..=a.max(b)).contains(&index));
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
                                    if let Some((_, end)) =
                                        &mut shell.workspace_shell.drawer.selection
                                    {
                                        *end = index;
                                        cx.notify();
                                    }
                                }));
                            }
                        })
                        .into_any_element()
                }
            }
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
        body.child(area)
    }

    fn retry_diff_in_tab(
        id: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        shared_button(id, Button::Bordered, true, window, cx)
            .debug_selector(move || id.into())
            .h(unit(28.0))
            .px(unit(11.0))
            .child("Retry")
            .on_click(cx.listener(|shell, _, _, cx| {
                shell.watch_diff(cx);
                cx.notify();
            }))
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
            cx.write_clipboard(
                gpui::ClipboardKind::Standard,
                gpui::ClipboardItem::new_string(patch.copy(a, b)),
            );
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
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
    fn sizes_format_as_compact_decimal_units() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1024), "1 KB");
        assert_eq!(format_size(2150), "2.1 KB");
        assert_eq!(format_size(3480), "3.4 KB");
        assert_eq!(format_size(1024 * 1024), "1 MB");
        assert_eq!(format_size(5 * 1024 * 1024 + 512 * 1024), "5.5 MB");
    }

    #[test]
    fn unified_hunks_number_each_side_and_copy_code_only() {
        let patch = Patch::parse(
            "@@ -5,2 +5,2 @@ fn a\n ctx\n-old\n+new\n@@ -30 +30 @@\n-x\n+y\n",
            DiffStatus::Modified,
        );
        assert_eq!(patch.first_change, 6);
        assert_eq!(patch.hunk_count, 2);
        assert_eq!(patch.copy(0, 6), "ctx\nold\nnew\nx\ny");
        let lines: Vec<&Line> = patch
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Line(line) => Some(line),
                Row::Separator(_) => None,
            })
            .collect();
        assert_eq!(lines[0].old, Some(5));
        assert_eq!(lines[1].old, Some(6));
        assert_eq!(lines[1].new, None);
        assert_eq!(lines[2].old, None);
        assert_eq!(lines[2].new, Some(6));
        assert_eq!(lines[4].new, Some(30));
        let first = patch
            .rows
            .first()
            .and_then(|row| match row {
                Row::Separator(hunk) => Some(hunk),
                Row::Line(_) => None,
            })
            .expect("first hunk separator");
        assert_eq!(first.range, "@@ -5,2 +5,2 @@");
        assert_eq!(first.symbol, "fn a");
        assert_eq!(first.skipped.as_deref(), Some("4 unchanged lines above"));
    }
}
