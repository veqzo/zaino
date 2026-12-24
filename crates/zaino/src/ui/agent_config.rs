//! Agent config Files mode split view (`DESIGN.md` §4.8, §12, §15.1).

use crate::ui::KeyboardControl as _;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    AnyElement, AppContext as _, Context, Entity, FontStyle, FontWeight, HighlightStyle,
    InteractiveElement as _, InteractiveText, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, StyledText, UnderlineStyle, Window,
    div, relative,
};
use tokio::runtime::Runtime;
use zaino_protocol::{ConfigCategoryKind, ConfigListParams, ConfigReadParams};

use crate::assets::FontFamilies;
use crate::daemon_client::{DaemonClient, DaemonNotification};
use crate::editor;
use crate::model::agent_config::cache::{parse_file_for_path, preview_hash};
use crate::model::agent_config::frontmatter::FrontmatterView;
use crate::model::agent_config::markdown::{InlineSpan, ListMarker, MarkdownBlock, MarkdownDoc};
use crate::model::agent_config::{FileRow, FilesAction, FilesModel, LoadStatus};
use crate::theme::{colors, unit};
use crate::ui::components::{Button, button as shared_button, section_label, surface};
use crate::ui::pixel_bar::PixelBar;

const INLINE_CODE_SCALE: f32 = 0.92;
const MARKDOWN_LINE_HEIGHT: f32 = 1.65;
const CODE_LINE_HEIGHT: f32 = 1.7;

/// GPUI view owning the Files mode file list, detail pane, and drift actions.
pub struct AgentConfigFiles {
    runtime: Arc<Runtime>,
    fonts: FontFamilies,
    reduce_motion: bool,
    model: FilesModel,
    client: Option<Arc<dyn DaemonClient>>,
    store_root: Option<PathBuf>,
    pixel_bar: Entity<PixelBar>,
    pixel_bar_bounds: crate::ui::animation_slot::AnimationSlot,
    notify_client: Option<Arc<dyn DaemonClient>>,
    editor_busy: bool,
    editor: editor::Editor,
    load_seq: u64,
    pending_select: Option<String>,
}

impl gpui::EventEmitter<crate::ui::EditorFailure> for AgentConfigFiles {}

impl AgentConfigFiles {
    /// Creates the Files mode view.
    pub(crate) fn new(
        runtime: Arc<Runtime>,
        fonts: FontFamilies,
        reduce_motion: bool,
        pixel_bar_bounds: crate::ui::animation_slot::AnimationSlot,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            runtime,
            fonts,
            reduce_motion,
            model: FilesModel::new(),
            client: None,
            store_root: None,
            pixel_bar: cx.new(|_| PixelBar::new(reduce_motion)),
            pixel_bar_bounds,
            notify_client: None,
            editor_busy: false,
            editor: editor::Editor::default(),
            load_seq: 0,
            pending_select: None,
        }
    }

    /// Attaches a live or mock [`DaemonClient`] and loads the Store file list once.
    pub fn attach_client(&mut self, client: &Arc<dyn DaemonClient>, cx: &mut Context<Self>) {
        let already_listening = self
            .notify_client
            .as_ref()
            .is_some_and(|existing| Arc::ptr_eq(existing, client));
        self.client = Some(Arc::clone(client));
        if !already_listening {
            self.notify_client = Some(Arc::clone(client));
            Self::listen_for_notifications(client, cx);
        }
        self.load_store_root(cx);
        self.refresh_list(cx);
    }

    /// Freezes the Regenerate bar at `progress` for deterministic headless screenshots.
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn freeze_regenerate_bar_for_screenshot(
        &mut self,
        progress: f32,
        cx: &mut Context<Self>,
    ) {
        self.pixel_bar
            .update(cx, |bar, cx| bar.show_progress_for_screenshot(progress, cx));
    }

    /// Updates the Reduce motion preference for the Regenerate pixel bar.
    pub(crate) fn set_reduce_motion(&mut self, reduce_motion: bool, cx: &mut Context<Self>) {
        if self.reduce_motion != reduce_motion {
            self.reduce_motion = reduce_motion;
            self.pixel_bar
                .update(cx, |bar, cx| bar.set_reduce_motion(reduce_motion, cx));
        }
    }

    pub(crate) fn set_editor(&mut self, editor: editor::Editor) {
        self.editor = editor;
    }

    pub(crate) fn pixel_bar_overlay(
        &self,
    ) -> (Entity<PixelBar>, crate::ui::animation_slot::AnimationSlot) {
        (self.pixel_bar.clone(), self.pixel_bar_bounds.clone())
    }

    pub(crate) fn pixel_bar_entity(&self) -> Entity<PixelBar> {
        self.pixel_bar.clone()
    }

    pub(crate) fn pixel_bar_visible(&self) -> bool {
        self.model.detail().is_some_and(|detail| detail.row.drifted)
    }

    /// Number of drifted files for the sidebar hint slot.
    #[must_use]
    pub fn drift_count(&self) -> usize {
        self.model.drift_count()
    }

    /// Currently selected Store path.
    #[must_use]
    pub fn selected_path(&self) -> Option<&str> {
        self.model.selected_path()
    }

    /// Opens a Store path in Files mode, refreshing the list when it is not loaded yet.
    pub fn open_store_path(&mut self, path: &str, cx: &mut Context<Self>) {
        if self.model.select(path) {
            self.load_file(path, cx);
            cx.notify();
            return;
        }
        self.pending_select = Some(path.to_owned());
        self.refresh_list(cx);
    }

    fn listen_for_notifications(client: &Arc<dyn DaemonClient>, cx: &mut Context<Self>) {
        let mut notifications = client.subscribe_notifications();
        cx.spawn(async move |this, cx| {
            loop {
                match notifications.recv().await {
                    Ok(notification) => {
                        if this
                            .update(cx, |view, cx| view.on_notification(notification, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "agent config notification receiver lagged");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        })
        .detach();
    }

    fn on_notification(&mut self, notification: DaemonNotification, cx: &mut Context<Self>) {
        if let DaemonNotification::ConfigChanged(changed) = notification {
            self.refresh_list(cx);
            if let Some(path) = self.model.on_config_changed(&changed.paths) {
                self.load_file(&path, cx);
            }
        }
    }

    fn load_store_root(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let task = self
            .runtime
            .spawn(async move { client.daemon_status().await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            drop(this.update(cx, |view, cx| {
                if let Ok(Ok(status)) = result {
                    view.store_root = Some(PathBuf::from(status.store_root));
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn refresh_list(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.model.set_list_status(LoadStatus::Loading);
        let task = self
            .runtime
            .spawn(async move { client.config_list(ConfigListParams::default()).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            drop(this.update(cx, |view, cx| {
                match result {
                    Ok(Ok(entries)) => {
                        view.model.set_list_status(LoadStatus::Idle);
                        let preferred = view.pending_select.take();
                        if let Some(path) = view
                            .model
                            .set_entries_preferring(entries, preferred.as_deref())
                        {
                            view.load_file(&path, cx);
                        }
                    }
                    Ok(Err(err)) => {
                        view.model
                            .set_list_status(LoadStatus::Error(err.to_string()));
                    }
                    Err(err) => {
                        view.model.set_list_status(LoadStatus::Error(format!(
                            "Failed to list Store files: {err}"
                        )));
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn load_file(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if !self.model.select(path) {
            return;
        }
        self.load_seq = self.load_seq.wrapping_add(1);
        let seq = self.load_seq;
        let selected = path.to_owned();
        let read_path = selected.clone();

        let task = self.runtime.spawn(async move {
            let read = client
                .config_read(ConfigReadParams { path: read_path })
                .await;
            match read {
                Ok(result) => {
                    let content = result.content;
                    match tokio::task::spawn_blocking(move || {
                        let hash = preview_hash(&selected, &content);
                        (selected, content, hash)
                    })
                    .await
                    {
                        Ok(parsed) => Ok(parsed),
                        Err(err) => Err(format!("Failed to read Store file: {err}")),
                    }
                }
                Err(err) => Err(err.to_string()),
            }
        });

        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            drop(this.update(cx, |view, cx| match outcome {
                Ok(Ok((selected, content, hash))) => {
                    if view.load_seq != seq {
                        return;
                    }
                    if let Some(parsed) = view.model.cached(&hash) {
                        drop(view.model.apply_parsed(hash, parsed));
                        cx.notify();
                        return;
                    }
                    view.parse_offthread(selected, content, hash, seq, cx);
                }
                Ok(Err(reason)) => {
                    if view.load_seq == seq {
                        view.model.set_detail_status(LoadStatus::Error(reason));
                        cx.notify();
                    }
                }
                Err(err) => {
                    if view.load_seq == seq {
                        view.model.set_detail_status(LoadStatus::Error(format!(
                            "Failed to read Store file: {err}"
                        )));
                        cx.notify();
                    }
                }
            }));
        })
        .detach();
    }

    fn parse_offthread(
        &self,
        path: String,
        content: String,
        hash: String,
        seq: u64,
        cx: &mut Context<Self>,
    ) {
        let task = self.runtime.spawn(async move {
            tokio::task::spawn_blocking(move || {
                (hash, Arc::new(parse_file_for_path(&path, &content)))
            })
            .await
        });
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            drop(this.update(cx, |view, cx| {
                if view.load_seq != seq {
                    return;
                }
                match outcome {
                    Ok(Ok((hash, parsed))) => {
                        drop(view.model.apply_parsed(hash, parsed));
                    }
                    Ok(Err(err)) | Err(err) => view.model.set_detail_status(LoadStatus::Error(
                        format!("Failed to parse Store file: {err}"),
                    )),
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn regenerate(&mut self, cx: &mut Context<Self>) {
        let Some(params) = self.model.regenerate_params() else {
            return;
        };
        let Some(client) = self.client.clone() else {
            self.model.fail_action("Daemon offline");
            cx.notify();
            return;
        };
        let target = params.overwrite.first().cloned();
        self.model.begin_action(FilesAction::Regenerate);
        self.pixel_bar
            .update(cx, |bar, cx| bar.start(self.reduce_motion, cx));

        let task = self
            .runtime
            .spawn(async move { client.config_regenerate(params).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            drop(this.update(cx, |view, cx| {
                match result {
                    Ok(Ok(report)) if report.entry_errors.is_empty() => {
                        let wrote_target = target.as_ref().is_none_or(|target| {
                            report.written_files.iter().any(|written| written == target)
                        });
                        if wrote_target {
                            view.model.finish_action(format!(
                                "Regenerated {} native file(s)",
                                report.written_files.len()
                            ));
                        } else {
                            view.pixel_bar.update(cx, PixelBar::reset);
                            view.model
                                .fail_action("Regenerate did not write the selected target");
                        }
                    }
                    Ok(Ok(report)) => {
                        view.pixel_bar.update(cx, PixelBar::reset);
                        view.model.fail_action(report.entry_errors.join("; "));
                    }
                    Ok(Err(err)) => {
                        view.pixel_bar.update(cx, PixelBar::reset);
                        view.model.fail_action(err.to_string());
                    }
                    Err(err) => {
                        view.pixel_bar.update(cx, PixelBar::reset);
                        view.model
                            .fail_action(format!("Regenerate task failed: {err}"));
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn adopt(&mut self, into_source: bool, cx: &mut Context<Self>) {
        let params = if into_source {
            self.model.adopt_into_source_params()
        } else {
            self.model.adopt_params()
        };
        let Some(params) = params else {
            return;
        };
        let Some(client) = self.client.clone() else {
            self.model.fail_action("Daemon offline");
            cx.notify();
            return;
        };
        self.model.begin_action(FilesAction::Adopt);

        let task = self.runtime.spawn(async move {
            if into_source {
                client.config_adopt_into_source(params).await
            } else {
                client.config_adopt(params).await
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            drop(this.update(cx, |view, cx| {
                match result {
                    Ok(Ok(report)) => {
                        let message = format!(
                            "Adopted into {} ({} bytes)",
                            report.store_path, report.bytes_written
                        );
                        view.model.finish_action(crate::ui::with_omitted_secrets(
                            message,
                            report.skipped_secret_count,
                        ));
                    }
                    Ok(Err(err)) => view.model.fail_action(err.to_string()),
                    Err(err) => view.model.fail_action(format!("Adopt task failed: {err}")),
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn open_selected_in_editor(&mut self, cx: &mut Context<Self>) {
        if self.editor_busy {
            return;
        }
        let Some(row) = self.model.selected_row().cloned() else {
            return;
        };
        let Some(store_root) = self.store_root.clone() else {
            self.model
                .fail_action("Store path is not available yet; reconnect and retry");
            cx.notify();
            return;
        };
        self.editor_busy = true;
        let editor = self.editor.clone();
        let task = self
            .runtime
            .spawn(async move { editor.open_store_file(store_root, row.path).await });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            drop(this.update(cx, |view, cx| {
                view.editor_busy = false;
                match outcome {
                    Ok(Ok(())) => view.model.set_message("Opened in external editor"),
                    Ok(Err(err)) => {
                        cx.emit(crate::ui::EditorFailure(err.clone()));
                        view.model.set_error(err);
                    }
                    Err(err) => {
                        let message = format!("Editor task failed: {err}");
                        cx.emit(crate::ui::EditorFailure(message.clone()));
                        view.model.set_error(message);
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn render_file_list(&self, cx: &mut Context<Self>) -> gpui::Div {
        let selected = self.model.selected_path();
        let mut rows = Vec::with_capacity(self.model.entries().len());
        for row in self.model.entries() {
            let is_selected = selected == Some(row.path.as_str());
            rows.push(render_file_row(row, is_selected, &self.fonts, cx));
        }

        let mut list = div()
            .w(unit(250.0))
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(colors::BORDER_FAINT.to_hsla())
            .child(crate::ui::scrollbar::scrolled(
                "files-list-scroll",
                div()
                    .id("files-list-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .p(unit(10.0))
                    .flex()
                    .flex_col()
                    .children(rows),
            ));
        if let Some(error) = self.model.list_status_error() {
            list = list.child(
                div()
                    .px(unit(10.0))
                    .pb(unit(10.0))
                    .text_size(unit(12.0))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error.to_owned()),
            );
        }
        list
    }

    fn render_detail(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(error) = self.model.detail_status_error() {
            return centered_message("Could not read file", error, colors::DANGER.to_hsla());
        }
        let Some(detail) = self.model.detail() else {
            return match self.model.detail_status() {
                LoadStatus::Loading => centered_message(
                    "Loading…",
                    "Reading the Store file",
                    colors::TEXT_3.to_hsla(),
                ),
                LoadStatus::Error(reason) => {
                    centered_message("Could not read file", reason, colors::DANGER.to_hsla())
                }
                LoadStatus::Idle => centered_message(
                    "Select a file",
                    "Choose a Store file on the left",
                    colors::TEXT_3.to_hsla(),
                ),
            };
        };

        let row = &detail.row;
        let tokens = row.token_label().unwrap_or_else(|| "≈?".to_owned());
        let subtitle = format!("{} · {tokens}", category_label(row.category));
        let editor_check = self
            .store_root
            .as_ref()
            .ok_or("Store path unavailable")
            .and_then(|root| self.editor.file(&root.to_string_lossy(), &row.path));

        let open_button = (row.category != ConfigCategoryKind::Mcp).then(|| {
            let enabled = editor_check.is_ok() && !self.editor_busy;
            let mut button = shared_button("open-in-editor", Button::Bordered, enabled, window, cx)
                .debug_selector(|| "open-in-editor".into())
                .h(unit(28.0))
                .px(unit(11.0))
                .text_color(colors::TEXT_BODY.to_hsla())
                .child(if self.editor_busy {
                    "Opening…"
                } else {
                    "Open in editor ↗"
                });
            match editor_check {
                Err(reason) => {
                    button = button
                        .opacity(0.45)
                        .tooltip(crate::ui::sync_row::sync_tooltip(reason.into()));
                }
                Ok(_) if !self.editor_busy => {
                    button = button
                        .on_click(cx.listener(|view, _, _, cx| view.open_selected_in_editor(cx)));
                }
                Ok(_) => {}
            }
            button
        });

        let mut header = div()
            .flex()
            .items_start()
            .justify_between()
            .gap(unit(12.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(unit(4.0))
                    .child(
                        div()
                            .text_size(unit(22.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors::TEXT.to_hsla())
                            .child(row.name.clone()),
                    )
                    .child(
                        div()
                            .font_family(self.fonts.ui.clone())
                            .text_size(unit(13.0))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child(subtitle),
                    ),
            );
        if let Some(open_button) = open_button {
            header = header.child(open_button);
        }

        let mut column = div()
            .debug_selector(|| "agent-config-detail".into())
            .max_w(unit(720.0))
            .px(unit(24.0))
            .py(unit(20.0))
            .flex()
            .flex_col()
            .gap(unit(14.0))
            .child(header);

        if let Some(error) = self.model.action().error.as_deref() {
            column = column.child(
                div()
                    .text_size(unit(12.0))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error.to_owned()),
            );
        } else if let Some(message) = self.model.action().message.as_deref() {
            column = column.child(
                div()
                    .text_size(unit(12.0))
                    .text_color(colors::SUCCESS.to_hsla())
                    .child(message.to_owned()),
            );
        }

        if row.drifted {
            column = column.child(self.render_drift_card(row, window, cx));
        }
        column = column.child(render_frontmatter_card(
            &detail.parsed.frontmatter,
            &self.fonts,
        ));
        column = column.child(render_markdown_card(
            &detail.parsed.markdown,
            &row.path,
            &self.fonts,
        ));

        crate::ui::scrollbar::scrolled(
            format!("detail-scroll-{}", row.path),
            div()
                .id(SharedString::from(format!("detail-scroll-{}", row.path)))
                .size_full()
                .overflow_y_scroll()
                .child(column),
        )
        .into_any_element()
    }

    fn render_drift_card(
        &self,
        row: &FileRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let running = self.model.action().running.is_some();
        let mut regenerate =
            shared_button("drift-regenerate", Button::Primary, !running, window, cx)
                .debug_selector(|| "drift-regenerate".into())
                .child("Regenerate");
        if !running {
            regenerate = regenerate.on_click(cx.listener(|view, _, _, cx| view.regenerate(cx)));
        }
        let adopt_enabled = !running && row.one_to_one;
        let mut adopt = shared_button("drift-adopt", Button::Bordered, adopt_enabled, window, cx)
            .debug_selector(|| "drift-adopt".into())
            .child("Adopt");
        if adopt_enabled {
            adopt = adopt.on_click(cx.listener(|view, _, _, cx| view.adopt(false, cx)));
        }
        let adopt_into_enabled = !running && row.adopt_into_source;
        let mut adopt_into_source = shared_button(
            "drift-adopt-into-source",
            Button::Bordered,
            adopt_into_enabled,
            window,
            cx,
        )
        .debug_selector(|| "drift-adopt-into-source".into())
        .child("Adopt into existing source");
        if adopt_into_enabled {
            adopt_into_source =
                adopt_into_source.on_click(cx.listener(|view, _, _, cx| view.adopt(true, cx)));
        }

        let mut card = div()
            .debug_selector(|| "drift-card".into())
            .rounded(unit(14.0))
            .border_1()
            .border_color(colors::DRIFT_BORDER.to_hsla())
            .bg(colors::NOTICE_BG.to_hsla())
            .p(unit(14.0))
            .flex()
            .flex_col()
            .gap(unit(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(unit(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(unit(0.0))
                            .text_size(unit(13.0))
                            .text_color(colors::TEXT_BODY.to_hsla())
                            .child("Drift: the file on disk differs from what Zaino generated."),
                    )
                    .child(regenerate),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(unit(8.0))
                    .child(adopt)
                    .child(adopt_into_source),
            );
        if let Some(reason) = self.model.adopt_blocked_reason() {
            card = card.child(
                div()
                    .text_size(unit(12.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(reason),
            );
        }
        card.child(
            div().mt(unit(2.0)).child(
                self.pixel_bar_bounds
                    .measure()
                    .w(unit(crate::ui::pixel_bar::GRID_WIDTH))
                    .h(unit(crate::ui::pixel_bar::GRID_HEIGHT)),
            ),
        )
    }
}

impl Render for AgentConfigFiles {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::AgentConfig);
        self.pixel_bar_bounds.age();
        div()
            .size_full()
            .flex()
            .flex_row()
            .child(self.render_file_list(cx))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .min_w(unit(0.0))
                    .child(self.render_detail(window, cx)),
            )
    }
}

fn render_file_row(
    row: &FileRow,
    selected: bool,
    fonts: &FontFamilies,
    cx: &mut Context<AgentConfigFiles>,
) -> gpui::Stateful<gpui::Div> {
    let path = row.path.clone();
    let token_label = row.token_label().unwrap_or_default();
    let row_id = format!("file-row-{}", row.path);
    let row_selector = row_id.clone();
    let name_selector = format!("file-row-name-{}", row.path);
    let dot_selector = format!("file-drift-dot-{}", row.path);
    let token_selector = format!("file-row-token-{}", row.path);
    div()
        .id(SharedString::from(row_id))
        .debug_selector(move || row_selector)
        .h(unit(34.0))
        .px(unit(10.0))
        .rounded(unit(9.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(unit(8.0))
        .cursor_pointer()
        .bg(if selected {
            colors::BG_HOVER.to_hsla()
        } else {
            colors::TRANSPARENT.to_hsla()
        })
        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
        .keyboard_control()
        .on_click(cx.listener(move |view, _, _, cx| view.load_file(&path, cx)))
        .child(
            div()
                .debug_selector(move || name_selector)
                .flex_1()
                .min_w(unit(0.0))
                .overflow_hidden()
                .font_family(fonts.mono.clone())
                .text_size(unit(12.0))
                .text_color(colors::TEXT.to_hsla())
                .child(row.name.clone()),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(unit(7.0))
                .flex_shrink_0()
                .child(
                    div()
                        .debug_selector(move || dot_selector)
                        .size(unit(6.0))
                        .rounded_full()
                        .bg(if row.drifted {
                            colors::ACCENT.to_hsla()
                        } else {
                            colors::TRANSPARENT.to_hsla()
                        }),
                )
                .child(
                    div()
                        .debug_selector(move || token_selector)
                        .font_family(fonts.mono.clone())
                        .text_size(unit(12.0))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(token_label),
                ),
        )
}

fn centered_message(title: &str, body: &str, error_color: gpui::Hsla) -> AnyElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(unit(8.0))
        .child(
            div()
                .text_size(unit(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors::TEXT.to_hsla())
                .child(title.to_owned()),
        )
        .child(
            div()
                .max_w(unit(420.0))
                .text_size(unit(12.0))
                .text_color(error_color)
                .child(body.to_owned()),
        )
        .into_any_element()
}

const fn category_label(category: ConfigCategoryKind) -> &'static str {
    match category {
        ConfigCategoryKind::Rules => "Rules",
        ConfigCategoryKind::Skills => "Skills",
        ConfigCategoryKind::Mcp => "MCP",
        ConfigCategoryKind::Policy => "Policy",
        ConfigCategoryKind::Commands => "Commands",
        ConfigCategoryKind::Agents => "Agents",
        ConfigCategoryKind::Roles => "Roles",
        ConfigCategoryKind::Lineups => "Lineups",
        ConfigCategoryKind::Settings => "Settings",
    }
}

fn render_frontmatter_card(frontmatter: &FrontmatterView, fonts: &FontFamilies) -> gpui::Div {
    if let Some(error) = &frontmatter.error {
        return surface()
            .debug_selector(|| "frontmatter-card".into())
            .border_color(colors::DANGER_BORDER.to_hsla())
            .bg(colors::DANGER_BG.to_hsla())
            .p(unit(14.0))
            .flex()
            .flex_col()
            .gap(unit(8.0))
            .child(section_label("FRONTMATTER"))
            .child(
                div()
                    .text_size(unit(12.0))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error.message.clone()),
            )
            .child(
                div()
                    .rounded(unit(8.0))
                    .bg(colors::BG_WINDOW.to_hsla())
                    .p(unit(10.0))
                    .font_family(fonts.mono.clone())
                    .text_size(unit(12.0))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(error.raw.clone()),
            );
    }
    if !frontmatter.present {
        return div()
            .debug_selector(|| "no-frontmatter".into())
            .text_size(unit(12.0))
            .text_color(colors::TEXT_MUTED.to_hsla())
            .child("No frontmatter in this file.");
    }
    if frontmatter.rows.is_empty() {
        return div();
    }

    surface()
        .debug_selector(|| "frontmatter-card".into())
        .px(unit(18.0))
        .pt(unit(12.0))
        .pb(unit(6.0))
        .flex()
        .flex_col()
        .child(section_label("FRONTMATTER").pb(unit(6.0)))
        .children(frontmatter.rows.iter().map(|row| {
            div()
                .py(unit(6.0))
                .border_t_1()
                .border_color(colors::BORDER_FAINT.to_hsla())
                .flex()
                .gap(unit(14.0))
                .child(
                    div()
                        .w(unit(130.0))
                        .flex_shrink_0()
                        .font_family(fonts.mono.clone())
                        .text_size(unit(11.5))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(row.key.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(unit(0.0))
                        .font_family(if row.is_description {
                            fonts.ui.clone()
                        } else {
                            fonts.mono.clone()
                        })
                        .text_size(unit(if row.is_description { 13.0 } else { 12.0 }))
                        .text_color(colors::TEXT_BODY.to_hsla())
                        .child(row.value.clone()),
                )
        }))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InlinePiece {
    text: String,
    bold: bool,
    italic: bool,
    code: bool,
    link: Option<String>,
}

fn inline_pieces(spans: &[InlineSpan]) -> Vec<InlinePiece> {
    let mut pieces = Vec::new();
    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        if span.code {
            pieces.push(InlinePiece {
                text: span.text.clone(),
                bold: span.bold,
                italic: span.italic,
                code: true,
                link: span.link.clone(),
            });
            continue;
        }
        let mut start = 0;
        for (index, ch) in span.text.char_indices() {
            if ch.is_whitespace() {
                let end = index + ch.len_utf8();
                push_inline_piece(&mut pieces, &span.text[start..end], span);
                start = end;
            }
        }
        if start < span.text.len() {
            push_inline_piece(&mut pieces, &span.text[start..], span);
        }
    }
    pieces
}

fn push_inline_piece(pieces: &mut Vec<InlinePiece>, text: &str, span: &InlineSpan) {
    if text.is_empty() {
        return;
    }
    pieces.push(InlinePiece {
        text: text.to_owned(),
        bold: span.bold,
        italic: span.italic,
        code: false,
        link: span.link.clone(),
    });
}

fn inline_piece_size(base_size: f32, code: bool) -> f32 {
    if code {
        base_size * INLINE_CODE_SCALE
    } else {
        base_size
    }
}

fn markdown_block_top(block: &MarkdownBlock, previous_is_list: bool) -> f32 {
    match block {
        MarkdownBlock::Heading { level: 2, .. } => 16.0,
        MarkdownBlock::Heading { .. } => 12.0,
        MarkdownBlock::ListItem { .. } if previous_is_list => 3.0,
        MarkdownBlock::Paragraph(_) | MarkdownBlock::ListItem { .. } => 8.0,
        MarkdownBlock::CodeBlock { .. } | MarkdownBlock::Rule => 10.0,
    }
}

fn render_markdown_card(
    markdown: &MarkdownDoc,
    file_path: &str,
    fonts: &FontFamilies,
) -> gpui::Div {
    let mut card = surface()
        .debug_selector(|| "markdown-card".into())
        .px(unit(22.0))
        .pt(unit(6.0))
        .pb(unit(18.0))
        .flex()
        .flex_col()
        .line_height(relative(MARKDOWN_LINE_HEIGHT))
        .text_color(colors::MARKDOWN_TEXT.to_hsla());
    let mut previous_is_list = false;
    for (index, block) in markdown.blocks.iter().enumerate() {
        card = card.child(render_block(
            block,
            file_path,
            index,
            previous_is_list,
            fonts,
        ));
        previous_is_list = matches!(block, MarkdownBlock::ListItem { .. });
    }
    card
}

fn render_block(
    block: &MarkdownBlock,
    file_path: &str,
    index: usize,
    previous_is_list: bool,
    fonts: &FontFamilies,
) -> AnyElement {
    let selector = format!("md-block-{file_path}-{index}");
    let top = markdown_block_top(block, previous_is_list);
    match block {
        MarkdownBlock::Heading { level, spans } => {
            let size = match level {
                1 => 18.0,
                2 => 15.0,
                _ => 13.0,
            };
            div()
                .debug_selector(move || selector)
                .mt(unit(top))
                .child(render_inline(
                    &format!("md-{file_path}-h{index}"),
                    spans,
                    fonts,
                    size,
                    FontWeight::SEMIBOLD,
                    colors::TEXT.to_hsla(),
                    colors::ACCENT_TEXT.to_hsla(),
                ))
                .into_any_element()
        }
        MarkdownBlock::Paragraph(spans) => div()
            .debug_selector(move || selector)
            .mt(unit(top))
            .child(render_inline(
                &format!("md-{file_path}-p{index}"),
                spans,
                fonts,
                13.0,
                FontWeight::NORMAL,
                colors::MARKDOWN_TEXT.to_hsla(),
                colors::ACCENT_TEXT.to_hsla(),
            ))
            .into_any_element(),
        MarkdownBlock::ListItem { marker, spans } => {
            let marker = match marker {
                ListMarker::Bullet => "•".to_owned(),
                ListMarker::Ordered(number) => format!("{number}."),
            };
            div()
                .debug_selector(move || selector)
                .relative()
                .mt(unit(top))
                .pl(unit(20.0))
                .child(
                    div()
                        .absolute()
                        .left(unit(3.0))
                        .top(unit(0.0))
                        .text_size(unit(13.0))
                        .line_height(relative(MARKDOWN_LINE_HEIGHT))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(marker),
                )
                .child(render_inline(
                    &format!("md-{file_path}-li{index}"),
                    spans,
                    fonts,
                    13.0,
                    FontWeight::NORMAL,
                    colors::MARKDOWN_TEXT.to_hsla(),
                    colors::ACCENT_TEXT.to_hsla(),
                ))
                .into_any_element()
        }
        MarkdownBlock::CodeBlock { language, code } => {
            let mut card = div()
                .debug_selector(move || selector)
                .mt(unit(top))
                .rounded(unit(10.0))
                .bg(colors::BG_WINDOW.to_hsla())
                .px(unit(14.0))
                .pt(unit(8.0))
                .pb(unit(10.0))
                .flex()
                .flex_col()
                .gap(unit(4.0));
            if let Some(language) = language {
                card = card.child(
                    div()
                        .font_family(fonts.mono.clone())
                        .text_size(unit(10.5))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(language.clone()),
                );
            }
            card.child(crate::ui::scrollbar::scrolled(
                format!("md-code-{file_path}-{index}"),
                div()
                    .id(SharedString::from(format!("md-code-{file_path}-{index}")))
                    .overflow_x_scroll()
                    .child(
                        div()
                            .font_family(fonts.mono.clone())
                            .text_size(unit(12.0))
                            .line_height(relative(CODE_LINE_HEIGHT))
                            .whitespace_nowrap()
                            .text_color(colors::TEXT_BODY.to_hsla())
                            .child(code.clone()),
                    ),
            ))
            .into_any_element()
        }
        MarkdownBlock::Rule => div()
            .debug_selector(move || selector)
            .mt(unit(top))
            .h(gpui::px(1.0))
            .bg(colors::BORDER_FAINT.to_hsla())
            .into_any_element(),
    }
}

fn render_inline(
    id: &str,
    spans: &[InlineSpan],
    fonts: &FontFamilies,
    base_size: f32,
    weight: FontWeight,
    color: gpui::Hsla,
    link_color: gpui::Hsla,
) -> AnyElement {
    let mut container = div().flex().flex_wrap().items_baseline();
    for (index, piece) in inline_pieces(spans).into_iter().enumerate() {
        let size = inline_piece_size(base_size, piece.code);
        let family = if piece.code {
            fonts.mono.clone()
        } else {
            fonts.ui.clone()
        };
        let link_url = piece.link.filter(|url| is_allowed_url(url));
        let piece_color = if piece.code {
            colors::TEXT.to_hsla()
        } else if link_url.is_some() {
            link_color
        } else {
            color
        };
        let mut highlights = Vec::new();
        let mut text_style = HighlightStyle::default();
        if piece.italic {
            text_style.font_style = Some(FontStyle::Italic);
        }
        if piece.code {
            text_style.background_color = Some(colors::INLINE_CODE_BG.to_hsla());
            text_style.color = Some(colors::TEXT.to_hsla());
        }
        if link_url.is_some() {
            text_style.color = Some(link_color);
            text_style.underline = Some(UnderlineStyle {
                thickness: gpui::px(1.0),
                color: Some(link_color),
                wavy: false,
            });
        }
        if text_style != HighlightStyle::default() {
            highlights.push((0..piece.text.len(), text_style));
        }
        let len = piece.text.len();
        let styled = StyledText::new(SharedString::from(piece.text)).with_highlights(highlights);
        let mut token = div()
            .flex_none()
            .whitespace_nowrap()
            .font_family(family)
            .text_size(unit(size))
            .font_weight(if piece.bold {
                FontWeight::SEMIBOLD
            } else {
                weight
            })
            .line_height(relative(MARKDOWN_LINE_HEIGHT))
            .text_color(piece_color);
        if let Some(url) = link_url {
            token = token.child(
                InteractiveText::new(SharedString::from(format!("{id}-t{index}")), styled)
                    .on_click(std::iter::once(0..len).collect(), move |_, _, app| {
                        app.open_url(&url);
                    }),
            );
        } else {
            token = token.child(styled);
        }
        container = container.child(token);
    }
    container.into_any_element()
}

fn is_allowed_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
}

#[cfg(test)]
mod tests {
    use super::{
        InlineSpan, ListMarker, MarkdownBlock, inline_piece_size, inline_pieces, markdown_block_top,
    };

    fn span(text: &str, code: bool) -> InlineSpan {
        InlineSpan {
            text: text.to_owned(),
            bold: false,
            italic: false,
            code,
            link: None,
        }
    }

    #[test]
    fn inline_code_uses_ninety_two_percent_size() {
        assert!((inline_piece_size(13.0, true) - 11.96).abs() < 1e-4);
        assert!((inline_piece_size(13.0, false) - 13.0).abs() < 1e-4);
    }

    #[test]
    fn inline_pieces_split_plain_words_and_keep_code_spans_whole() {
        let pieces = inline_pieces(&[
            span("Use ", false),
            span("cargo test", true),
            span(" now", false),
        ]);
        let texts: Vec<_> = pieces.iter().map(|piece| piece.text.as_str()).collect();
        assert_eq!(texts, ["Use ", "cargo test", " ", "now"]);
        assert!(pieces[1].code);
        assert!(!pieces[0].code);
    }

    #[test]
    fn markdown_list_spacing_is_eight_first_then_three() {
        let item = MarkdownBlock::ListItem {
            marker: ListMarker::Bullet,
            spans: Vec::new(),
        };
        assert_eq!(markdown_block_top(&item, false), 8.0);
        assert_eq!(markdown_block_top(&item, true), 3.0);
        assert_eq!(
            markdown_block_top(
                &MarkdownBlock::Heading {
                    level: 2,
                    spans: Vec::new(),
                },
                false,
            ),
            16.0
        );
        assert_eq!(
            markdown_block_top(
                &MarkdownBlock::Heading {
                    level: 1,
                    spans: Vec::new(),
                },
                false,
            ),
            12.0
        );
        assert_eq!(
            markdown_block_top(&MarkdownBlock::Paragraph(Vec::new()), false),
            8.0
        );
        assert_eq!(
            markdown_block_top(
                &MarkdownBlock::CodeBlock {
                    language: None,
                    code: String::new(),
                },
                false,
            ),
            10.0
        );
    }
}
