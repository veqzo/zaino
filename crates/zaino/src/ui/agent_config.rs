//! Agent config Files mode split view (`DESIGN.md` §4.8, §12, §15.1).

use crate::ui::KeyboardControl as _;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    AnyElement, AppContext as _, Context, Entity, FontStyle, FontWeight, HighlightStyle,
    InteractiveElement as _, InteractiveText, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, StyledText, UnderlineStyle, Window,
    div, px,
};
use tokio::runtime::Runtime;
use zaino_protocol::{ConfigCategoryKind, ConfigListParams, ConfigReadParams};

use crate::assets::FontFamilies;
use crate::daemon_client::{DaemonClient, DaemonNotification};
use crate::editor;
use crate::model::agent_config::cache::{content_hash, parse_file};
use crate::model::agent_config::frontmatter::FrontmatterView;
use crate::model::agent_config::markdown::{InlineSpan, ListMarker, MarkdownBlock, MarkdownDoc};
use crate::model::agent_config::{FileRow, FilesAction, FilesModel, LoadStatus};
use crate::theme::{colors, layout};
use crate::ui::pixel_bar::PixelBar;

/// GPUI view owning the Files mode file list, detail pane, and drift actions.
pub struct AgentConfigFiles {
    runtime: Arc<Runtime>,
    fonts: FontFamilies,
    reduce_motion: bool,
    model: FilesModel,
    client: Option<Arc<dyn DaemonClient>>,
    store_root: Option<PathBuf>,
    pixel_bar: Entity<PixelBar>,
    notify_client: Option<Arc<dyn DaemonClient>>,
    editor_busy: bool,
    editor: editor::Editor,
    load_seq: u64,
    pending_select: Option<String>,
}

impl gpui::EventEmitter<crate::ui::EditorFailure> for AgentConfigFiles {}

impl AgentConfigFiles {
    /// Creates the Files mode view.
    pub fn new(
        runtime: Arc<Runtime>,
        fonts: FontFamilies,
        reduce_motion: bool,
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

    /// Updates the Reduce motion preference for the Regenerate pixel bar.
    pub fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.reduce_motion = reduce_motion;
    }

    pub(crate) fn set_editor(&mut self, editor: editor::Editor) {
        self.editor = editor;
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

        let task = self.runtime.spawn(async move {
            let read = client
                .config_read(ConfigReadParams { path: selected })
                .await;
            match read {
                Ok(result) => {
                    let content = result.content;
                    match tokio::task::spawn_blocking(move || {
                        let hash = content_hash(&content);
                        (content, hash)
                    })
                    .await
                    {
                        Ok(pair) => Ok(pair),
                        Err(err) => Err(format!("Failed to read Store file: {err}")),
                    }
                }
                Err(err) => Err(err.to_string()),
            }
        });

        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            drop(this.update(cx, |view, cx| match outcome {
                Ok(Ok((content, hash))) => {
                    if view.load_seq != seq {
                        return;
                    }
                    if let Some(parsed) = view.model.cached(&hash) {
                        drop(view.model.apply_parsed(hash, parsed));
                        cx.notify();
                        return;
                    }
                    view.parse_offthread(content, hash, seq, cx);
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

    fn parse_offthread(&self, content: String, hash: String, seq: u64, cx: &mut Context<Self>) {
        let task = self
            .runtime
            .spawn_blocking(move || (hash, Arc::new(parse_file(&content))));
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            drop(this.update(cx, |view, cx| {
                if view.load_seq != seq {
                    return;
                }
                match outcome {
                    Ok((hash, parsed)) => {
                        drop(view.model.apply_parsed(hash, parsed));
                    }
                    Err(err) => view.model.set_detail_status(LoadStatus::Error(format!(
                        "Failed to parse Store file: {err}"
                    ))),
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
            .w(px(250.0))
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
                    .p(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children(rows),
            ));
        if let Some(error) = self.model.list_status_error() {
            list = list.child(
                div()
                    .px(px(10.0))
                    .pb(px(10.0))
                    .text_size(px(12.0))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error.to_owned()),
            );
        }
        list
    }

    fn render_detail(&self, cx: &mut Context<Self>) -> AnyElement {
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

        let open_button = (row.category != ConfigCategoryKind::Mcp).then(|| {
            let button = div()
                .id("open-in-editor")
                .h(px(28.0))
                .px(px(12.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(colors::BORDER.to_hsla())
                .flex()
                .items_center()
                .cursor_pointer()
                .text_size(px(12.0))
                .text_color(if self.editor_busy {
                    colors::TEXT_MUTED.to_hsla()
                } else {
                    colors::TEXT_2.to_hsla()
                })
                .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                .keyboard_control()
                .child(if self.editor_busy {
                    "Opening…"
                } else {
                    "Open in editor"
                });
            match self
                .store_root
                .as_ref()
                .ok_or("Store path unavailable")
                .and_then(|root| self.editor.file(&root.to_string_lossy(), &row.path))
            {
                Err(reason) => button
                    .opacity(0.45)
                    .tooltip(crate::ui::sync_row::sync_tooltip(reason.into())),
                Ok(_) => {
                    button.on_click(cx.listener(|view, _, _, cx| view.open_selected_in_editor(cx)))
                }
            }
        });

        let mut header = div()
            .flex()
            .items_start()
            .justify_between()
            .gap(px(16.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(22.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors::TEXT.to_hsla())
                            .child(row.name.clone()),
                    )
                    .child(
                        div()
                            .font_family(self.fonts.mono.clone())
                            .text_size(px(12.0))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child(subtitle),
                    ),
            );
        if let Some(open_button) = open_button {
            header = header.child(open_button);
        }

        let mut column = div()
            .max_w(px(720.0))
            .p(px(24.0))
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(header);

        if let Some(error) = self.model.action().error.as_deref() {
            column = column.child(
                div()
                    .text_size(px(12.0))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error.to_owned()),
            );
        } else if let Some(message) = self.model.action().message.as_deref() {
            column = column.child(
                div()
                    .text_size(px(12.0))
                    .text_color(colors::SUCCESS.to_hsla())
                    .child(message.to_owned()),
            );
        }

        if row.drifted {
            column = column.child(self.render_drift_card(row, cx));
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

    fn render_drift_card(&self, row: &FileRow, cx: &mut Context<Self>) -> gpui::Div {
        let running = self.model.action().running.is_some();
        let mut card = div()
            .rounded(px(layout::CARD_RADIUS))
            .border_1()
            .border_color(colors::WARNING.to_hsla())
            .bg(colors::BG_CARD.to_hsla())
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors::WARNING.to_hsla())
                    .child("DRIFT"),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(format!(
                        "The native file `{}` differs from the Store version.",
                        row.native_path.as_deref().unwrap_or("(unknown target)")
                    )),
            );

        let regenerate = action_button(
            "drift-regenerate",
            "Regenerate",
            !running,
            cx.listener(|view, _, _, cx| view.regenerate(cx)),
        );
        let adopt = action_button(
            "drift-adopt",
            "Adopt",
            !running && row.one_to_one,
            cx.listener(|view, _, _, cx| view.adopt(false, cx)),
        );
        let adopt_into_source = action_button(
            "drift-adopt-into-source",
            "Adopt into existing source",
            !running && row.adopt_into_source,
            cx.listener(|view, _, _, cx| view.adopt(true, cx)),
        );

        card = card.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(regenerate)
                .child(adopt)
                .child(adopt_into_source)
                .child(self.pixel_bar.clone()),
        );
        if let Some(reason) = self.model.adopt_blocked_reason() {
            card = card.child(
                div()
                    .text_size(px(12.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(reason),
            );
        }
        card
    }
}

impl Render for AgentConfigFiles {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_row()
            .child(self.render_file_list(cx))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .min_w(px(0.0))
                    .child(self.render_detail(cx)),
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
    div()
        .id(SharedString::from(format!("file-row-{}", row.path)))
        .h(px(34.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .cursor_pointer()
        .bg(if selected {
            colors::BG_SELECTED.to_hsla()
        } else {
            colors::TRANSPARENT.to_hsla()
        })
        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
        .keyboard_control()
        .on_click(cx.listener(move |view, _, _, cx| view.load_file(&path, cx)))
        .child(div().size(px(6.0)).rounded_full().bg(if row.drifted {
            colors::WARNING.to_hsla()
        } else {
            colors::TRANSPARENT.to_hsla()
        }))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .font_family(fonts.mono.clone())
                .text_size(px(12.0))
                .text_color(if selected {
                    colors::TEXT.to_hsla()
                } else {
                    colors::TEXT_2.to_hsla()
                })
                .child(row.name.clone()),
        )
        .child(
            div()
                .font_family(fonts.mono.clone())
                .text_size(px(10.5))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(token_label),
        )
}

fn centered_message(title: &str, body: &str, error_color: gpui::Hsla) -> AnyElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors::TEXT.to_hsla())
                .child(title.to_owned()),
        )
        .child(
            div()
                .max_w(px(420.0))
                .text_size(px(12.0))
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

fn action_button(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let button = div()
        .id(id)
        .h(px(28.0))
        .px(px(12.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(colors::BORDER.to_hsla())
        .flex()
        .items_center()
        .text_size(px(12.0))
        .text_color(if enabled {
            colors::TEXT.to_hsla()
        } else {
            colors::TEXT_MUTED.to_hsla()
        })
        .child(label);
    if enabled {
        button
            .cursor_pointer()
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
            .keyboard_control()
            .on_click(on_click)
    } else {
        button
    }
}

fn render_frontmatter_card(frontmatter: &FrontmatterView, fonts: &FontFamilies) -> gpui::Div {
    if let Some(error) = &frontmatter.error {
        return div()
            .rounded(px(layout::CARD_RADIUS))
            .border_1()
            .border_color(colors::DANGER_BORDER.to_hsla())
            .bg(colors::DANGER_BG.to_hsla())
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(section_label("FRONTMATTER"))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(colors::DANGER.to_hsla())
                    .child(error.message.clone()),
            )
            .child(
                div()
                    .rounded(px(8.0))
                    .bg(colors::BG_WINDOW.to_hsla())
                    .p(px(10.0))
                    .font_family(fonts.mono.clone())
                    .text_size(px(12.0))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(error.raw.clone()),
            );
    }
    if !frontmatter.present {
        return div()
            .text_size(px(12.0))
            .text_color(colors::TEXT_MUTED.to_hsla())
            .child("No frontmatter in this file.");
    }
    if frontmatter.rows.is_empty() {
        return div();
    }

    div()
        .rounded(px(layout::CARD_RADIUS))
        .border_1()
        .border_color(colors::BORDER_CARD.to_hsla())
        .bg(colors::BG_CARD.to_hsla())
        .px(px(18.0))
        .pt(px(12.0))
        .pb(px(6.0))
        .flex()
        .flex_col()
        .child(section_label("FRONTMATTER"))
        .children(frontmatter.rows.iter().map(|row| {
            div()
                .py(px(6.0))
                .border_t_1()
                .border_color(colors::BORDER_FAINT.to_hsla())
                .flex()
                .gap(px(14.0))
                .child(
                    div()
                        .w(px(130.0))
                        .flex_shrink_0()
                        .font_family(fonts.mono.clone())
                        .text_size(px(11.5))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(row.key.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .font_family(if row.is_description {
                            fonts.ui.clone()
                        } else {
                            fonts.mono.clone()
                        })
                        .text_size(px(if row.is_description { 13.0 } else { 12.0 }))
                        .text_color(colors::TEXT_2.to_hsla())
                        .child(row.value.clone()),
                )
        }))
}

fn render_markdown_card(
    markdown: &MarkdownDoc,
    file_path: &str,
    fonts: &FontFamilies,
) -> gpui::Div {
    div()
        .rounded(px(layout::CARD_RADIUS))
        .bg(colors::BG_CARD.to_hsla())
        .px(px(22.0))
        .pt(px(6.0))
        .pb(px(18.0))
        .flex()
        .flex_col()
        .children(
            markdown
                .blocks
                .iter()
                .enumerate()
                .map(|(index, block)| render_block(block, file_path, index, fonts)),
        )
}

fn render_block(
    block: &MarkdownBlock,
    file_path: &str,
    index: usize,
    fonts: &FontFamilies,
) -> AnyElement {
    match block {
        MarkdownBlock::Heading { level, spans } => {
            let (size, above) = match level {
                1 => (18.0, 12.0),
                2 => (15.0, 16.0),
                _ => (13.0, 12.0),
            };
            div()
                .mt(px(above))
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
            .mt(px(8.0))
            .child(render_inline(
                &format!("md-{file_path}-p{index}"),
                spans,
                fonts,
                13.0,
                FontWeight::NORMAL,
                colors::TEXT_BODY.to_hsla(),
                colors::ACCENT_TEXT.to_hsla(),
            ))
            .into_any_element(),
        MarkdownBlock::ListItem { marker, spans } => {
            let marker = match marker {
                ListMarker::Bullet => "•".to_owned(),
                ListMarker::Ordered(number) => format!("{number}."),
            };
            div()
                .mt(px(3.0))
                .pl(px(20.0))
                .flex()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(marker),
                )
                .child(render_inline(
                    &format!("md-{file_path}-li{index}"),
                    spans,
                    fonts,
                    13.0,
                    FontWeight::NORMAL,
                    colors::TEXT_BODY.to_hsla(),
                    colors::ACCENT_TEXT.to_hsla(),
                ))
                .into_any_element()
        }
        MarkdownBlock::CodeBlock { language, code } => {
            let mut card = div()
                .mt(px(10.0))
                .rounded(px(10.0))
                .bg(colors::BG_WINDOW.to_hsla())
                .px(px(14.0))
                .pt(px(8.0))
                .pb(px(10.0))
                .flex()
                .flex_col()
                .gap(px(4.0));
            if let Some(language) = language {
                card = card.child(
                    div()
                        .font_family(fonts.mono.clone())
                        .text_size(px(10.5))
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
                            .text_size(px(12.0))
                            .whitespace_nowrap()
                            .text_color(colors::TEXT_BODY.to_hsla())
                            .child(code.clone()),
                    ),
            ))
            .into_any_element()
        }
        MarkdownBlock::Rule => div()
            .mt(px(10.0))
            .h(px(1.0))
            .bg(colors::BORDER_FAINT.to_hsla())
            .into_any_element(),
    }
}

fn render_inline(
    id: &str,
    spans: &[InlineSpan],
    fonts: &FontFamilies,
    text_size: f32,
    weight: FontWeight,
    color: gpui::Hsla,
    link_color: gpui::Hsla,
) -> AnyElement {
    let mut text = String::new();
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut code_ranges: Vec<(Range<usize>, SharedString)> = Vec::new();
    let mut links: Vec<(Range<usize>, String)> = Vec::new();

    for span in spans {
        let start = text.len();
        text.push_str(&span.text);
        let end = text.len();
        if start == end {
            continue;
        }
        let mut style = HighlightStyle::default();
        if span.bold {
            style.font_weight = Some(FontWeight::SEMIBOLD);
        }
        if span.italic {
            style.font_style = Some(FontStyle::Italic);
        }
        if span.code {
            style.background_color = Some(colors::BG_HOVER.to_hsla());
            code_ranges.push((start..end, fonts.mono.clone()));
        }
        if let Some(link) = &span.link
            && is_allowed_url(link)
        {
            style.color = Some(link_color);
            style.underline = Some(UnderlineStyle {
                thickness: px(1.0),
                color: Some(link_color),
                wavy: false,
            });
            links.push((start..end, link.clone()));
        }
        if style != HighlightStyle::default() {
            highlights.push((start..end, style));
        }
    }

    let styled = StyledText::new(text)
        .with_highlights(highlights)
        .with_font_family_overrides(code_ranges);
    let container = div()
        .text_size(px(text_size))
        .font_weight(weight)
        .text_color(color);
    if links.is_empty() {
        return container.child(styled).into_any_element();
    }

    let ranges: Vec<Range<usize>> = links.iter().map(|(range, _)| range.clone()).collect();
    let urls: Vec<String> = links.into_iter().map(|(_, url)| url).collect();
    container
        .child(
            InteractiveText::new(SharedString::from(id.to_owned()), styled).on_click(
                ranges,
                move |index, _, app| {
                    if let Some(url) = urls.get(index) {
                        app.open_url(url);
                    }
                },
            ),
        )
        .into_any_element()
}

fn is_allowed_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
}

fn section_label(label: &'static str) -> gpui::Div {
    crate::theme::typography(crate::theme::TextRole::Section)
        .pb(px(6.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors::TEXT_MUTED.to_hsla())
        .child(label)
}
